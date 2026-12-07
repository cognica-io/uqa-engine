//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate row security on proposed tuple images before constraints and publication.

use crate::{
    mutation::{
        rows::{self, context::MutationRowContext},
        triggers::TriggeredDocument,
    },
    query::{
        document_projection::TupleHeaderProjection, row_security, sources::SourceContext, CTEScope,
    },
    routines::{TriggerInput, TriggerTuple},
    OwnedPhysicalRow, PhysicalRow, RowSchema,
};
use uqa_core::{
    memory::{OwnedProductionControl, Produced, ProductionControl, ProductionVec},
    DocId,
};
use uqa_sql::{
    ast::RowCommand,
    catalog::{
        roles::RoleReference,
        row_security::{PolicyPredicate, PolicyQualifiers},
    },
    ColumnType, SQLError,
};
use uqa_storage::document_store::Document;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    Insert,
    Conflict,
    Update,
    MergeUpdate,
    MergeDelete,
}

impl Check {
    fn predicate(self, command: Command) -> (RowCommand, PolicyPredicate, bool) {
        match self {
            Self::Insert => (
                RowCommand::Insert,
                PolicyPredicate::WithCheck,
                !matches!(command, Command::Merge { returning: false }),
            ),
            Self::Update => (RowCommand::Update, PolicyPredicate::WithCheck, true),
            Self::Conflict => (RowCommand::Update, PolicyPredicate::Using, true),
            Self::MergeUpdate => (RowCommand::Update, PolicyPredicate::Using, false),
            Self::MergeDelete => (RowCommand::Delete, PolicyPredicate::Using, false),
        }
    }
}

struct Clause<'a> {
    kind: Check,
    policy: Option<Produced<String>>,
    reads_tuple_header: bool,
    alternatives: Produced<Vec<row_security::PreparedPolicyExpression<'a>>>,
}

struct TableChecks<'a> {
    command: Command,
    qualifier: Produced<String>,
    resources: OwnedProductionControl,
    visible: Option<row_security::ReadPolicies<'a>>,
    clauses: Produced<Vec<Clause<'a>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Insert { updates: bool },
    Update,
    Delete,
    Merge { returning: bool },
}

impl Command {
    fn checks(self) -> &'static [Check] {
        match self {
            Self::Insert { updates: false } => &[Check::Insert],
            Self::Insert { updates: true } => &[Check::Insert, Check::Conflict, Check::Update],
            Self::Update => &[Check::Update],
            Self::Delete => &[],
            Self::Merge { .. } => &[
                Check::MergeUpdate,
                Check::Update,
                Check::MergeDelete,
                Check::Insert,
            ],
        }
    }
}

/// An existing row reads its stored header. A proposed row carries the tuple selected by its BEFORE triggers.
pub(crate) enum PolicyRow<'a> {
    Stored(&'a Document),
    Proposed {
        row: &'a TriggeredDocument,
        input: &'a crate::batch::TupleSlot,
    },
}

/// Prepared for the effective privilege subject once per statement, including streaming inputs.
pub struct MutationPolicies<'a>(Option<TableChecks<'a>>);

impl<'a> MutationPolicies<'a> {
    pub(crate) fn prepare<S: Clone + 'static>(
        source: &SourceContext<'a, S>,
        scope: &CTEScope<S>,
        table_name: &str,
        target_subject: Option<&RoleReference>,
        command: Command,
        reads_target: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let catalog = scope.catalog_read_view()?;
        let resolution = scope.relation_name_resolution_with_control(control)?;
        let subject = match target_subject {
            Some(subject) => subject,
            None => scope.privilege_subject()?,
        };
        let Some((relation, table)) = row_security::protected_table(
            &catalog,
            &resolution,
            table_name,
            subject,
            scope,
            control,
        )?
        else {
            return Ok(Self(None));
        };
        let mut scope = scope.returning_statement_snapshot_scope_with_control(control)?;
        if let Some(subject) = target_subject {
            scope.set_privilege_subject_with_control(Some(subject), control)?;
        }
        let row_type = table
            .catalog_oids
            .row_type_reference_with_control(relation, control)?
            .map(|reference| {
                let (reference, memory) = reference.into_parts();
                (ColumnType::Composite(reference), memory)
            });
        let schema = uqa_sql::schema::constraints::row_policy_schema_with_control(
            &relation.name,
            &table.columns,
            row_type.as_ref().map(|(ty, _)| ty),
            control,
        )?;
        let qualifiers = |command, predicate| {
            row_security::qualifiers(table, &catalog, subject, command, predicate, control)
        };
        let select = reads_target
            .then(|| qualifiers(RowCommand::Select, PolicyPredicate::Using))
            .transpose()?;
        let filter_command = match command {
            Command::Delete => Some(RowCommand::Delete),
            Command::Update => Some(RowCommand::Update),
            Command::Insert { .. } | Command::Merge { .. } => None,
        };
        let using = filter_command
            .map(|op| qualifiers(op, PolicyPredicate::Using))
            .transpose()?;
        let visible =
            if using.is_some() || matches!(command, Command::Merge { .. }) && select.is_some() {
                let clauses =
                    PolicyQualifiers::using_clauses(using.iter().chain(select.iter()), control)?;
                Some(row_security::ReadPolicies::from_clauses(
                    source, &scope, &schema, &clauses, control,
                )?)
            } else {
                None
            };
        let mut clauses = ProductionVec::new(*control);
        for &kind in command.checks() {
            let (op, predicate, include_select) = kind.predicate(command);
            let group = qualifiers(op, predicate)?;
            let select = select.as_ref().filter(|_| include_select);
            let checks =
                PolicyQualifiers::check_clauses(std::iter::once(&group).chain(select), control)?;
            for check in checks.iter() {
                let clause = Clause {
                    kind,
                    reads_tuple_header: check
                        .alternatives
                        .iter()
                        .any(|qualifier| qualifier.expression.reads_own_tuple_header()),
                    policy: check
                        .policy
                        .map(|name| control.copy_text(name))
                        .transpose()?,
                    alternatives: row_security::lower(
                        source,
                        &scope,
                        &schema,
                        check.alternatives,
                        control,
                    )?,
                };
                clauses.push_produced(control.finish(clause, control.empty_reservation())?)?;
            }
        }
        Ok(Self(Some(TableChecks {
            command,
            qualifier: control.copy_text(&relation.name)?,
            resources: control.capture(),
            visible,
            clauses: clauses.finish()?,
        })))
    }

    pub(crate) fn tuple_header_projection(&self, kind: Check) -> TupleHeaderProjection {
        if self.0.as_ref().is_some_and(|checks| {
            checks
                .clauses
                .iter()
                .any(|clause| clause.kind == kind && clause.reads_tuple_header)
        }) {
            TupleHeaderProjection::PreserveHeader
        } else {
            TupleHeaderProjection::ValuesOnly
        }
    }

    pub(crate) fn applies(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn filters_target(&self) -> bool {
        self.0.as_ref().is_some_and(|table| table.visible.is_some())
    }

    pub(crate) fn allows_target(&self, row: &OwnedPhysicalRow) -> Result<bool, SQLError> {
        let Some(table) = &self.0 else {
            return Ok(true);
        };
        let Some(policies) = &table.visible else {
            return Ok(true);
        };
        policies.allows(&table.target_schema(&row.schema)?, &row.row)
    }

    pub(crate) fn check_document(
        &self,
        kind: Check,
        context: MutationRowContext<'_>,
        target: &str,
        storage: &str,
        id: DocId,
        row: PolicyRow<'_>,
    ) -> Result<(), SQLError> {
        let Some(checks) = &self.0 else {
            return Ok(());
        };
        let (document, metadata) = match row {
            PolicyRow::Stored(document) => (
                document,
                context
                    .tuples
                    .document_metadata(storage, id)?
                    .unwrap_or_default()
                    .into(),
            ),
            PolicyRow::Proposed { row, input } => {
                let metadata = if self.tuple_header_projection(kind).retains_header() {
                    checks.proposed_metadata(kind, context, storage, id, row, input)?
                } else {
                    uqa_storage::DocumentMetadata::default().into()
                };
                (&row.document, metadata)
            }
        };
        let row = rows::target_row_for_storage_optional_with_metadata(
            context,
            target,
            Some(storage),
            &checks.qualifier,
            Some(id),
            document,
            None,
            metadata,
        )?;
        checks.check(kind, &row.schema, &row.row)
    }

    pub(crate) fn check_target(&self, kind: Check, row: &OwnedPhysicalRow) -> Result<(), SQLError> {
        let Some(checks) = &self.0 else {
            return Ok(());
        };
        checks.check(kind, &checks.target_schema(&row.schema)?, &row.row)
    }

    pub(crate) fn check_update_route(
        &self,
        context: MutationRowContext<'_>,
        target: &str,
        storage: &str,
        id: DocId,
        route: &super::referential::PartitionUpdateRoute,
    ) -> Result<(), SQLError> {
        if let super::referential::PartitionUpdateRoute::Rewrite {
            row, destination, ..
        } = route
        {
            self.check_document(
                Check::Update,
                context,
                target,
                destination.as_deref().unwrap_or(storage),
                id,
                PolicyRow::Proposed {
                    row,
                    input: &crate::batch::TupleSlot::Virtual,
                },
            )?;
        }
        Ok(())
    }
}

impl TableChecks<'_> {
    fn proposed_metadata(
        &self,
        kind: Check,
        context: MutationRowContext<'_>,
        storage: &str,
        id: DocId,
        row: &TriggeredDocument,
        slot: &crate::batch::TupleSlot,
    ) -> Result<crate::query::document_projection::TupleProjectionMetadata, SQLError> {
        use crate::batch::TupleSlot;
        use crate::query::document_projection::TupleProjectionMetadata;
        use uqa_sql::catalog::node_tree::expressions::ExpressionRelations;
        use uqa_sql::expr::composites;
        let stored = |metadata| match row.tuple {
            TriggerTuple::Copied(_) => TupleProjectionMetadata::Copied(metadata),
            _ => TupleProjectionMetadata::Stored(metadata),
        };
        let record_type = match row.tuple {
            TriggerTuple::Original(TriggerInput::Old) | TriggerTuple::Copied(TriggerInput::Old) => {
                return Ok(stored(
                    context
                        .tuples
                        .document_metadata(storage, id)?
                        .unwrap_or_default(),
                ));
            }
            TriggerTuple::Original(TriggerInput::New) | TriggerTuple::Copied(TriggerInput::New) => {
                match slot {
                    TupleSlot::Physical(tuple) => {
                        return Ok(match tuple.heap {
                            Some(metadata) => stored(metadata),
                            None => TupleProjectionMetadata::Formed(
                                composites::FormedTupleHeader::from_minimal_tuple(),
                            ),
                        })
                    }
                    TupleSlot::Virtual => match (kind, self.command) {
                        (Check::Insert, Command::Insert { .. }) => {
                            Some(composites::TupleType::anonymous())
                        }
                        _ => None,
                    },
                }
            }
            TriggerTuple::Formed(row_type) => Some(row_type),
        };
        let layout = context.catalog.range_relation(storage)?;
        Ok(TupleProjectionMetadata::Formed(
            composites::form_tuple_header_with_control(
                &layout.descriptor,
                record_type
                    .unwrap_or_else(|| composites::TupleType::unmodified(layout.row_type.oid)),
                context.catalog.routines.composite_types(),
                &self.resources.control(),
                |name| row.document.get(name),
            )?,
        ))
    }

    /// Stored policies see the declaring table name even when the DML statement aliases its target.
    fn target_schema(&self, schema: &RowSchema) -> Result<RowSchema, SQLError> {
        if schema.has_qualifier(&self.qualifier) {
            return Ok(schema.clone());
        }
        RowSchema::with_relation_qualifier_with_control(
            schema,
            &self.qualifier,
            &self.resources.control(),
        )
    }

    fn check(&self, kind: Check, schema: &RowSchema, row: &PhysicalRow) -> Result<(), SQLError> {
        for clause in self.clauses.iter().filter(|clause| clause.kind == kind) {
            if !row_security::matches_any(&clause.alternatives, schema, row)? {
                let name = clause
                    .policy
                    .as_ref()
                    .map_or_else(String::new, |name| format!(" \"{}\"", name.as_str()));
                let (image, using) = match kind {
                    Check::Insert | Check::Update => ("new", ""),
                    Check::Conflict => ("new", " (USING expression)"),
                    Check::MergeUpdate | Check::MergeDelete => ("target", " (USING expression)"),
                };
                return Err(SQLError::Routine {
                    sqlstate: "42501".into(),
                    message: format!(
                        "{image} row violates row-level security policy{name}{using} for table \"{}\"",
                        self.qualifier.as_str()
                    ),
                });
            }
        }
        Ok(())
    }
}
