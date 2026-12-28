//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical CHECK, key, and foreign-key enforcement with transaction-scoped locking.
pub mod context;
mod deferred;
mod foreign_key_lookup;
pub(crate) use foreign_key_lookup::find_exact_foreign_key_parent;
pub use foreign_key_lookup::find_foreign_key_parent;
mod diagnostics;
pub(crate) use diagnostics::foreign_key_key;
pub mod index_keys;
mod keys;
mod parent_keys;
pub mod period;
mod routing;
mod statement;
mod violations;
use crate::mutation::{
    candidate::{MutationLockTarget, PhysicalDocumentIdentity},
    errors::{dml_storage_error, missing_document_error},
    locking::lock_tuple_target,
};
pub use context::ConstraintContext;
pub use deferred::validate_deferred_constraint_checks;
pub(crate) use diagnostics::enforced_key_description;
use index_keys::EnforcedKeyExecution;
pub(crate) use keys::lock_deleted_keys;
pub(super) use keys::recheck_key;
pub(crate) use keys::validate_period_exclusion;
pub(super) use keys::KeyChecks;
pub use keys::{
    lock_document_key_dependencies, validate_key_constraints,
    validate_key_constraints_with_previous, without_overlaps_conflict,
};
use parent_keys::foreign_key_parent_index;
use period::{period_foreign_key_is_covered, PeriodParentIds};
pub use routing::{partition_insert_target, validate_partition_constraint};
pub use statement::{statement_relation, statement_relation_with_control, ConstraintStatement};
use uqa_core::{DocId, Value};
use uqa_sql::{
    ast::{ForeignKey, TableKeyConstraint},
    semantics::foreign_keys::{
        foreign_key_comparison_types, foreign_key_lookup_values, foreign_key_parent_values,
        foreign_key_relation_name, foreign_key_values, ForeignKeyComparison, ForeignKeyLookup,
    },
    semantics::partition::foreign_key_scan_tables,
    SQLError, SQLParam,
};
use uqa_storage::document_store::Document;
pub(crate) use violations::{existing_check, existing_null, null_values};
pub use violations::{
    partition_rejection_error, trigger_view_check_violation, view_check_violation,
};

/// Check the constraints of a row that `statement` inserts into `table`, or of an existing row that a table alteration validates when `statement` is `None`.
pub fn validate_document_constraints(
    context: ConstraintContext<'_>,
    statement: Option<ConstraintStatement<'_>>,
    table: &str,
    document: &Document,
    params: &[SQLParam],
    ignored_doc_id: Option<DocId>,
) -> Result<(), SQLError> {
    validate_document_non_key_constraints(context, statement, table, document, params)?;
    validate_key_constraints(context, table, document, ignored_doc_id)
}

/// Check the proposed row after its policies and before resolving a conflict or writing an index entry.
pub(crate) fn validate_insert_row(
    context: ConstraintContext<'_>,
    triggers: &super::triggers::context::TriggerContext<'_>,
    statement: ConstraintStatement<'_>,
    table: &str,
    document: &Document,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    validate_document_non_key_constraints(context, Some(statement), table, document, params)?;
    // The ordinary row checks include a directly named partition. A routed row also needs its bound checked if its leaf has BEFORE ROW INSERT triggers (ExecInsert).
    if statement.relation != table
        && super::triggers::has_before_insert_row_trigger(triggers, table)?
    {
        validate_partition_constraint(context, statement, table, document, params)?;
    }
    Ok(())
}

/// Check the constraints of the row that `statement` writes in place of `old_document`.
pub fn validate_document_rewrite_constraints(
    context: ConstraintContext<'_>,
    statement: ConstraintStatement<'_>,
    table: &str,
    old_document: &Document,
    new_document: &Document,
    params: &[SQLParam],
    doc_id: DocId,
) -> Result<(), SQLError> {
    validate_document_non_key_constraints_with_old(
        context,
        Some(statement),
        table,
        new_document,
        params,
        Some(old_document),
    )?;
    validate_key_constraints_with_previous(
        context,
        table,
        new_document,
        Some(doc_id),
        Some(old_document),
    )
}

/// Check the NOT NULL, CHECK, partition and foreign key constraints of a row that `statement` inserts into `table`, or of an existing row that a table alteration validates when `statement` is `None`.
pub fn validate_document_non_key_constraints(
    context: ConstraintContext<'_>,
    statement: Option<ConstraintStatement<'_>>,
    table: &str,
    document: &Document,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    validate_document_non_key_constraints_with_old(
        context, statement, table, document, params, None,
    )
}

pub(super) fn validate_document_non_key_constraints_with_old(
    context: ConstraintContext<'_>,
    statement: Option<ConstraintStatement<'_>>,
    table: &str,
    document: &Document,
    params: &[SQLParam],
    old_document: Option<&Document>,
) -> Result<(), SQLError> {
    validate_row_checks(
        context,
        statement,
        table,
        document,
        params,
        old_document.is_none(),
    )?;
    // A statement's rows are checked against their foreign keys when the statement has written them (`referential::checks`); a table alteration validates an existing row here.
    match statement {
        Some(_) => Ok(()),
        None => validate_existing_row_foreign_keys(context, table, document),
    }
}

/// Check a row that a table rewrite produced against the table's validated NOT NULL and CHECK constraints before it replaces the existing row, as `ATRewriteTable` does; the rewrite validates foreign keys once every row is written.
pub fn validate_rewritten_row(
    context: ConstraintContext<'_>,
    table: &str,
    document: &Document,
) -> Result<(), SQLError> {
    validate_row_checks(context, None, table, document, &[], false)
}

/// The NOT NULL, CHECK and, for a row an INSERT writes into a partition it names, partition constraints of a row.
fn validate_row_checks(
    context: ConstraintContext<'_>,
    statement: Option<ConstraintStatement<'_>>,
    table: &str,
    document: &Document,
    params: &[SQLParam],
    inserted: bool,
) -> Result<(), SQLError> {
    let definitions = context
        .catalog
        .try_describe_table(table)
        .map_err(|err| dml_storage_error("constraint validation", err))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let check_constraints = context
        .catalog
        .try_check_constraint_definitions(table)
        .map_err(|err| dml_storage_error("constraint validation", err))?;
    let required_virtual_columns = definitions
        .iter()
        .filter(|column| {
            column.generated.as_ref().is_some_and(|generated| {
                generated.kind == uqa_sql::ast::GeneratedColumnKind::Virtual
            })
        })
        .filter(|column| {
            column.not_null
                || check_constraints.iter().any(|constraint| {
                    constraint.enforced
                        && uqa_sql::schema::dependencies::schema_expr_references_column(
                            &constraint.expr,
                            &column.name,
                        )
                })
        })
        .map(|column| column.name.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let logical_document = if required_virtual_columns.is_empty() {
        None
    } else {
        let mut logical_document = document.clone();
        crate::query::generated::materialize_selected_virtual_generated_columns(
            context.catalog,
            &definitions,
            &mut logical_document,
            &required_virtual_columns,
        )?;
        Some(logical_document)
    };
    let document = logical_document.as_ref().unwrap_or(document);

    validate_not_null_columns(context, statement, &definitions, table, document)?;

    let scope = check_constraints
        .iter()
        .any(|constraint| {
            constraint.enforced
                && (statement.is_some() || constraint.validated)
                && constraint.partition_constraint.is_none()
        })
        .then(|| {
            crate::schema::check_rows::CheckRowScope::new(
                context.partitions.types,
                table,
                &definitions,
            )
        })
        .transpose()?;

    // `PostgreSQL` evaluates a relation's CHECK constraints in the order of their names (`CheckConstraintFetch`), so a row that fails several reports the first.
    let mut check_constraints = check_constraints;
    check_constraints.sort_by(|left, right| left.name.cmp(&right.name));
    for constraint in check_constraints {
        // An existing row was never checked against a NOT VALID constraint, which a table alteration therefore leaves unchecked as well.
        if !constraint.enforced || (statement.is_none() && !constraint.validated) {
            continue;
        }
        let accepted = if let Some(partition) = constraint.partition_constraint.as_ref() {
            uqa_sql::semantics::partition::partition_constraint_accepts_document(
                &context.partitions,
                table,
                &partition.spec,
                &partition.bound,
                document,
            )?
        } else {
            let result = scope
                .as_ref()
                .expect("an applicable ordinary CHECK has a row scope")
                .evaluate(
                    context.partitions.expressions,
                    &constraint.expr,
                    document,
                    params,
                )?;
            matches!(result, Value::Null) || uqa_sql::expr::truthy(&result)?
        };
        if !accepted {
            let label = constraint
                .name
                .as_deref()
                .ok_or_else(|| SQLError::Internal("enforced check has no catalog name".into()))?;
            return Err(violations::check_violation(
                context, statement, table, label, document,
            ));
        }
    }

    // A partition that an INSERT names checks its partition constraint after its other constraints; a row routed to it from a partitioned table it belongs to was checked by routing (`ExecInsert`).
    if let Some(statement) = statement {
        if inserted && statement.relation == table {
            validate_partition_constraint(context, statement, table, document, params)?;
        }
    }
    Ok(())
}

/// Check an existing row that a table alteration validates against the table's validated foreign keys, as `PostgreSQL` validates a foreign key whatever the replication role.
fn validate_existing_row_foreign_keys(
    context: ConstraintContext<'_>,
    table: &str,
    document: &Document,
) -> Result<(), SQLError> {
    for fk in context
        .catalog
        .try_foreign_keys(table)
        .map_err(|err| dml_storage_error("constraint validation", err))?
    {
        if !fk.enforced || !fk.validated {
            continue;
        }
        let Some(lookup) =
            foreign_key_lookup_values(context.partitions.catalog, table, &fk, document)?
        else {
            continue;
        };
        require_foreign_key_parent(context, table, &fk, &lookup, document)?;
    }
    Ok(())
}

/// `insert or update on table "fk" violates foreign key constraint "c"` with the key that is missing from the referenced table, unless the current role may not read its columns.
pub(crate) fn referencing_row_violation(
    context: ConstraintContext<'_>,
    table: &str,
    name: &str,
    fk: &ForeignKey,
    document: &Document,
) -> Result<SQLError, SQLError> {
    let values = fk
        .local_columns
        .iter()
        .map(|column| document.get(column).cloned().unwrap_or(Value::Null))
        .collect::<Vec<_>>();
    let referenced = foreign_key_relation_name(&fk.ref_table);
    let key = foreign_key_key(
        context,
        table,
        &fk.local_columns,
        table,
        &fk.local_columns,
        &values,
    )?;
    Ok(SQLError::Diagnostic {
        sqlstate: "23503".into(),
        message: format!(
            "insert or update on table \"{}\" violates foreign key constraint \"{}\"",
            foreign_key_relation_name(table),
            name
        ),
        detail: Some(match key {
            Some(key) => format!("{key} is not present in table \"{referenced}\"."),
            None => format!("Key is not present in table \"{referenced}\"."),
        }),
        hint: None,
    }
    .on_table_constraint(table, name))
}

/// Require the row that the referencing row `document` of `table` references through `fk` and lock it `FOR KEY SHARE`, as `RI_FKey_check` does; a temporal key requires referenced rows that cover its period.
pub(crate) fn require_foreign_key_parent(
    context: ConstraintContext<'_>,
    table: &str,
    fk: &ForeignKey,
    lookup: &ForeignKeyLookup,
    document: &Document,
) -> Result<(), SQLError> {
    if fk.period {
        let (covered, parent_ids) =
            period::period_foreign_key_parent_rows(context, fk, &lookup.values)?;
        if !covered {
            return Err(referencing_row_violation(
                context,
                table,
                uqa_sql::semantics::foreign_keys::foreign_key_name(fk)?,
                fk,
                document,
            )?);
        }
        for parent in parent_ids
            .as_ref()
            .map(PeriodParentIds::read)
            .transpose()?
            .into_iter()
            .flatten()
        {
            let parent = parent?;
            let _target = lock_tuple_target(
                context.locks,
                &parent.table,
                &fk.ref_table,
                parent.doc_id,
                uqa_sql::ast::LockStrength::ForKeyShare,
            )?;
        }
        return Ok(());
    }
    if lock_foreign_key_parent(context, fk, lookup)? {
        Ok(())
    } else {
        Err(referencing_row_violation(
            context,
            table,
            uqa_sql::semantics::foreign_keys::foreign_key_name(fk)?,
            fk,
            document,
        )?)
    }
}

pub fn authorize_foreign_key_parent_namespace(
    context: ConstraintContext<'_>,
    foreign_key: &ForeignKey,
) -> Result<(), SQLError> {
    let relation =
        uqa_core::RelationIdentity::from_legacy_name(&foreign_key.ref_table).map_err(|error| {
            SQLError::Internal(format!(
                "decode stored FOREIGN KEY relation `{}`: {error}",
                foreign_key.ref_table
            ))
        })?;
    context.namespace.require_schema_privilege(
        &relation.schema,
        &context.namespace.current_role(),
        crate::catalog::security::schema::SchemaACLPrivilege::Usage,
    )
}

/// `PostgreSQL` checks the NOT NULL columns in column order, those of virtual generated columns after the others (`ExecConstraints`).
fn validate_not_null_columns(
    context: ConstraintContext<'_>,
    statement: Option<ConstraintStatement<'_>>,
    definitions: &[uqa_sql::ast::ColumnDef],
    table: &str,
    document: &Document,
) -> Result<(), SQLError> {
    let is_virtual = |column: &uqa_sql::ast::ColumnDef| {
        column
            .generated
            .as_ref()
            .is_some_and(|generated| generated.kind == uqa_sql::ast::GeneratedColumnKind::Virtual)
    };
    let stored = definitions.iter().filter(|column| !is_virtual(column));
    let virtual_columns = definitions.iter().filter(|column| is_virtual(column));
    for col_def in stored.chain(virtual_columns) {
        if !col_def.not_null
            || (statement.is_none() && !col_def.not_null_validated)
            || col_def.auto_increment.as_ref().is_some_and(|provenance| {
                provenance.kind == uqa_sql::ast::AutoIncrementKind::Legacy
            })
        {
            continue;
        }
        if matches!(document.get(&col_def.name), Some(Value::Null) | None) {
            return Err(violations::not_null_violation(
                context,
                statement,
                table,
                &col_def.name,
                document,
            ));
        }
    }

    Ok(())
}

/// A storage patch checks NULL writes after row selection and locking. Reconstruct a complete image only when a NOT NULL diagnostic needs it, without reevaluating assignments through the general UPDATE path.
pub(super) fn validate_patch_not_null(
    context: ConstraintContext<'_>,
    table: &str,
    doc_id: uqa_core::DocId,
    definitions: &[uqa_sql::ast::ColumnDef],
    columns: &[String],
    updates: &Document,
) -> Result<(), SQLError> {
    if !definitions
        .iter()
        .any(|column| column.not_null && matches!(updates.get(&column.name), Some(Value::Null)))
    {
        return Ok(());
    }
    let mut document = context.reads.get_document(table, doc_id)?.ok_or_else(|| {
        SQLError::Internal("locked UPDATE target disappeared before constraint validation".into())
    })?;
    document.extend(
        updates
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    let relation = statement_relation(context, table)?;
    let statement = ConstraintStatement::new(&relation, columns);
    validate_not_null_columns(context, Some(statement), definitions, table, &document)
}

/// Lock the referenced row that `local_values` names `FOR KEY SHARE`, following a delete and reinsert or a key change that a wait reveals, and report whether the row exists. `PostgreSQL` 18 holds the lock until the referencing transaction ends; after a wait the READ COMMITTED snapshot is refreshed until the row carrying the key is locked.
fn lock_foreign_key_parent(
    context: ConstraintContext<'_>,
    fk: &ForeignKey,
    local_values: &ForeignKeyLookup,
) -> Result<bool, SQLError> {
    loop {
        context.cancellation.check()?;
        let Some(parent) = find_foreign_key_parent(context, fk, local_values)? else {
            return Ok(false);
        };
        let target = lock_tuple_target(
            context.locks,
            &parent.table,
            &fk.ref_table,
            parent.doc_id,
            uqa_sql::ast::LockStrength::ForKeyShare,
        )?;
        let MutationLockTarget::Present {
            doc_id: locked_parent,
            recheck,
        } = target
        else {
            context.transactions.refresh_explicit_statement_snapshot()?;
            continue;
        };
        if recheck {
            context.transactions.refresh_explicit_statement_snapshot()?;
        }
        let locked_parent = PhysicalDocumentIdentity {
            table: parent.table,
            doc_id: locked_parent,
        };
        match find_foreign_key_parent(context, fk, local_values)? {
            Some(current_parent) if current_parent == locked_parent => return Ok(true),
            None => return Ok(false),
            Some(_) => context.transactions.refresh_explicit_statement_snapshot()?,
        }
    }
}

/// Immediate and deferred checks both report the identity of the referencing table.
pub(crate) fn referenced_key_error(
    relation: &str,
    owner: &uqa_core::RelationIdentity,
    constraint: &str,
    shown: Option<String>,
    restrict: bool,
) -> SQLError {
    let referencing = &owner.name;
    let (sqlstate, message, reference) = if restrict {
        (
            "23001",
            format!(
                "update or delete on table \"{relation}\" violates RESTRICT setting of foreign key constraint \"{constraint}\" on table \"{referencing}\""
            ),
            "is referenced",
        )
    } else {
        (
            "23503",
            format!(
                "update or delete on table \"{relation}\" violates foreign key constraint \"{constraint}\" on table \"{referencing}\""
            ),
            "is still referenced",
        )
    };
    SQLError::Diagnostic {
        sqlstate: sqlstate.into(),
        message,
        detail: Some(match shown {
            Some(shown) => format!("{shown} {reference} from table \"{referencing}\"."),
            None => format!("Key {reference} from table \"{referencing}\"."),
        }),
        hint: None,
    }
    .with_objects(uqa_sql::error::DiagnosticObjects::relation(owner).with_constraint(constraint))
}
