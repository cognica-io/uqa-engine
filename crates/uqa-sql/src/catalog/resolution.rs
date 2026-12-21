//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Relation namespace inputs for static SQL analysis.

use crate::catalog::roles::RoleReference;
use crate::SQLError;

mod attached;
pub use attached::{AttachedObject, AttachmentTarget};
mod production;
mod relkind;
pub use relkind::{CatalogRelationKind, RelationKindCatalog};

/// Resolve one strict regclass argument, accepting the catalog OID or its SQL spelling.
pub fn strict_regclass_oid(
    function: &str,
    arguments: &[uqa_core::Value],
    resolve: &mut dyn FnMut(&str) -> Result<Option<i64>, SQLError>,
) -> Result<Option<i64>, SQLError> {
    use uqa_core::Value;
    let [argument] = arguments else {
        return Err(SQLError::BadArity {
            name: function.into(),
            expected: "1".into(),
            actual: arguments.len(),
        });
    };
    match argument {
        Value::Null => Ok(None),
        Value::Int(oid) => Ok(Some(*oid)),
        Value::Str(name) | Value::FixedChar(name) => {
            resolve(name)?.map(Some).ok_or_else(|| SQLError::Routine {
                sqlstate: "42P01".into(),
                message: format!("relation \"{name}\" does not exist"),
            })
        }
        value => Err(SQLError::TypeMismatch(format!(
            "{function} requires regclass, got {value:?}"
        ))),
    }
}

/// The usable namespace order and creation target of one analysis. An explicitly placed `pg_catalog` can leave the lookup order unchanged while changing the creation namespace, which `SearchPathMatchesCurrentEnvironment` also compares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveSearchPath {
    pub schemas: Vec<String>,
    pub creation_namespace: Option<String>,
}

impl uqa_core::memory::ObserveAllocations for EffectiveSearchPath {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.schemas)?;
        observer.child(&self.creation_namespace)
    }
}

/// `PostgreSQL`'s `RestrictSearchPath` explicitly puts the temporary namespace *after* the system catalog.
pub fn restricted_search_path() -> Vec<String> {
    vec![
        super::PG_CATALOG_SCHEMA.into(),
        super::temporary_namespace::TEMPORARY_SCHEMA_ALIAS.into(),
    ]
}

/// Immutable session inputs used to resolve unqualified relation names during one statement.
#[derive(Clone)]
pub struct RelationNameResolution {
    pub search_path: Vec<String>,
    pub temporary_schema: String,
    pub temporary_namespace_allocated: bool,
    pub current_user: RoleReference,
    pub lookup_mode: RelationLookupMode,
}

/// Whether a query resolves session-visible names or follows catalog identities captured when a stored expression was defined.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelationLookupMode {
    Dynamic,
    Bound,
}

impl RelationLookupMode {
    pub fn from_bound(relations_bound: bool) -> Self {
        if relations_bound {
            Self::Bound
        } else {
            Self::Dynamic
        }
    }
}

impl RelationNameResolution {
    pub fn search_path(&self) -> &[String] {
        &self.search_path
    }

    pub fn search_path_contains(&self, schema: &str) -> bool {
        self.search_path.iter().any(|candidate| candidate == schema)
    }

    pub fn current_user(&self) -> &RoleReference {
        &self.current_user
    }

    pub fn lookup_mode(&self) -> RelationLookupMode {
        self.lookup_mode
    }

    pub fn qualified_schema(&self, name: &str) -> Result<Option<(String, String)>, SQLError> {
        let (schema, _) = uqa_core::RelationIdentity::parse_reference(name).map_err(|error| {
            SQLError::Internal(format!("resolve catalog relation `{name}`: {error}"))
        })?;
        Ok(schema.map(|schema| {
            let resolved = if schema == crate::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS
            {
                self.temporary_schema.clone()
            } else {
                schema.clone()
            };
            (schema, resolved)
        }))
    }

    pub fn set_lookup_mode(&mut self, lookup_mode: RelationLookupMode) -> RelationLookupMode {
        std::mem::replace(&mut self.lookup_mode, lookup_mode)
    }

    pub fn raw_relation_lookup_candidates(
        &self,
        name: &str,
    ) -> Result<Vec<uqa_core::RelationIdentity>, SQLError> {
        let (schema, relation) =
            uqa_core::RelationIdentity::parse_reference(name).map_err(|error| {
                SQLError::Internal(format!("resolve catalog relation `{name}`: {error}"))
            })?;
        if let Some(schema) = schema {
            let schema = if schema == crate::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS {
                self.temporary_schema.clone()
            } else {
                schema
            };
            return Ok(vec![uqa_core::RelationIdentity::new(schema, relation)]);
        }
        Ok(candidates::unqualified_candidates(
            &self.temporary_schema,
            &self.search_path,
            &relation,
        ))
    }
}

/// A relation of the catalog and the kind `getRelationDescription` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    Table,
    Index,
    Sequence,
    View,
    MaterializedView,
    ForeignTable,
    /// The relation of a standalone composite type, which belongs to the type.
    CompositeType,
}

impl RelationKind {
    /// Relations for which `PostgreSQL` creates the negative-numbered system attributes.
    pub const fn has_system_columns(self) -> bool {
        matches!(
            self,
            Self::Table | Self::MaterializedView | Self::ForeignTable | Self::Sequence
        )
    }

    /// The physical kind `pg_class` records for this relation. Partitioned tables and their indexes have distinct catalog codes.
    pub const fn catalog_code(self, partitioned: bool) -> &'static str {
        self.catalog_kind(partitioned).catalog_code()
    }

    pub const fn catalog_kind(self, partitioned: bool) -> CatalogRelationKind {
        match self {
            Self::Table if partitioned => CatalogRelationKind::PartitionedTable,
            Self::Index if partitioned => CatalogRelationKind::PartitionedIndex,
            Self::Table => CatalogRelationKind::Table,
            Self::Index => CatalogRelationKind::Index,
            Self::Sequence => CatalogRelationKind::Sequence,
            Self::View => CatalogRelationKind::View,
            Self::MaterializedView => CatalogRelationKind::MaterializedView,
            Self::ForeignTable => CatalogRelationKind::ForeignTable,
            Self::CompositeType => CatalogRelationKind::CompositeType,
        }
    }

    pub const fn description(self) -> &'static str {
        self.catalog_kind(false).description()
    }

    /// `get_relkind_objtype` uses the type that owns a composite relation in ownership errors.
    pub const fn ownership_description(self) -> &'static str {
        match self {
            Self::CompositeType => "type",
            kind => kind.description(),
        }
    }

    pub const fn drop_kind(self) -> crate::ast::DropKind {
        use crate::ast::DropKind;
        match self {
            Self::Table => DropKind::Table,
            Self::Index => DropKind::Index,
            Self::Sequence => DropKind::Sequence,
            Self::View => DropKind::View,
            Self::MaterializedView => DropKind::MaterializedView,
            Self::ForeignTable => DropKind::ForeignTable,
            Self::CompositeType => DropKind::Type,
        }
    }
}

impl std::fmt::Display for RelationKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.description())
    }
}

impl From<crate::ast::AlterViewKind> for RelationKind {
    fn from(kind: crate::ast::AlterViewKind) -> Self {
        match kind {
            crate::ast::AlterViewKind::View => Self::View,
            crate::ast::AlterViewKind::MaterializedView => Self::MaterializedView,
        }
    }
}

impl From<super::view::StoredViewKind> for RelationKind {
    fn from(kind: super::view::StoredViewKind) -> Self {
        match kind {
            super::view::StoredViewKind::View => Self::View,
            super::view::StoredViewKind::Materialized => Self::MaterializedView,
        }
    }
}

/// Complete outcome of resolving one relation reference through a statement namespace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelationResolution {
    Found(String, RelationKind),
    MissingRelation,
    MissingSchema(String),
}

impl RelationResolution {
    /// Require a relation with the original schema lookup diagnostic.
    pub fn require(self, name: &str) -> Result<(String, RelationKind), SQLError> {
        match self {
            Self::Found(canonical, kind) => Ok((canonical, kind)),
            Self::MissingSchema(schema) => Err(crate::SQLError::Routine {
                sqlstate: "3F000".into(),
                message: format!("schema \"{schema}\" does not exist"),
            }),
            Self::MissingRelation => Err(crate::SQLError::Routine {
                sqlstate: "42P01".into(),
                message: format!("relation \"{name}\" does not exist"),
            }),
        }
    }

    /// Dropping an object attached to a relation distinguishes missing schemas from missing relations.
    pub fn for_attached_object_drop(
        self,
        requested: &str,
        if_exists: bool,
        mut notice: impl FnMut(crate::SQLNotice),
    ) -> Option<Self> {
        match self {
            Self::MissingSchema(schema) if if_exists => {
                notice(crate::SQLNotice::notice(format!(
                    "schema \"{schema}\" does not exist, skipping"
                )));
                None
            }
            Self::MissingRelation if if_exists => {
                notice(crate::SQLNotice::notice(format!(
                    "relation \"{}\" does not exist, skipping",
                    crate::error::RequestedRelationName(requested)
                )));
                None
            }
            found => Some(found),
        }
    }

    /// Collapse namespace absence only for SQL boundaries whose contract reports an undefined relation for either absence outcome.
    pub fn into_found(self) -> Option<(String, RelationKind)> {
        match self {
            Self::Found(name, kind) => Some((name, kind)),
            Self::MissingRelation | Self::MissingSchema(_) => None,
        }
    }
}

pub fn missing_relation_notice(name: &str) -> Result<String, crate::SQLError> {
    let (_, local_name) =
        uqa_core::RelationIdentity::parse_reference(name).map_err(crate::SQLError::Internal)?;
    Ok(format!(
        "relation \"{local_name}\" does not exist, skipping"
    ))
}

/// Bind rename-source diagnostics without losing the distinction between missing schemas and relations.
pub fn resolve_relation_rename_source(
    resolution: RelationResolution,
    name: &str,
    if_exists: bool,
    notice: &mut dyn FnMut(&str),
) -> Result<Option<(String, RelationKind)>, crate::SQLError> {
    if if_exists && !matches!(resolution, RelationResolution::Found(..)) {
        notice(&missing_relation_notice(name)?);
        return Ok(None);
    }
    resolution.require(name).map(Some)
}

pub mod candidates;

pub mod creation;

/// The name `PostgreSQL`'s object descriptions give `relation`: its own name, quoted as an identifier needs, when the search path finds that relation by it, and its schema-qualified name otherwise.
pub fn described_relation_name(
    relation: &uqa_core::RelationIdentity,
    resolve: impl FnOnce(&str) -> Result<RelationResolution, SQLError>,
) -> Result<String, SQLError> {
    let local = crate::expr::quote_ident(&relation.name);
    let visible = match resolve(&local)? {
        RelationResolution::Found(found, _) => uqa_core::RelationIdentity::from_legacy_name(&found)
            .is_ok_and(|found| found == *relation),
        RelationResolution::MissingRelation | RelationResolution::MissingSchema(_) => false,
    };
    Ok(if visible {
        local
    } else {
        format!("{}.{local}", crate::expr::quote_ident(&relation.schema))
    })
}

/// Decode a relation identity already selected by binding. A stored identity must name its schema and must never resolve through the current search path or temporary-schema alias.
pub fn bound_relation_identity(name: &str) -> Result<uqa_core::RelationIdentity, SQLError> {
    Ok(bound_relation_identity_with_control(
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .expect("ordinary bound identity"))
}

/// Decode an already bound relation without consulting a search path. Exact original names and diagnostic buffers use the supplied allowance.
pub fn bound_relation_identity_with_control(
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<uqa_core::RelationIdentity>, SQLError> {
    super::work::inline(bound_relation_identity_with_work(name, control, &mut ()))
}

/// Decode an already selected relation identity and its original diagnostic under the caller's work window.
pub async fn bound_relation_identity_with_work<W: super::work::Work + Send>(
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut W,
) -> Result<uqa_core::memory::Produced<uqa_core::RelationIdentity>, SQLError> {
    use super::work::{text_parts, ReferenceWork};
    use uqa_core::RelationReferenceInputError;
    control.check()?;
    let reference = match uqa_core::RelationIdentity::try_borrowed_reference_from(
        name,
        &mut ReferenceWork { control, work },
    )
    .await
    {
        Ok(reference) => reference,
        Err(RelationReferenceInputError::Input(error)) => return Err(error),
        Err(RelationReferenceInputError::Reference(error)) => {
            let [prefix, value, suffix] = error.message_parts();
            let message = text_parts(
                work,
                &[
                    "decode bound relation `",
                    name,
                    "`: ",
                    prefix,
                    value,
                    suffix,
                ],
                control,
            )
            .await?;
            return Err(SQLError::admit_internal_message(message, control)?);
        }
    };
    let Some(schema) = reference.schema else {
        let message = text_parts(
            work,
            &[
                "bound query contains non-canonical relation reference `",
                name,
                "`",
            ],
            control,
        )
        .await?;
        return Err(SQLError::admit_internal_message(message, control)?);
    };
    reference
        .identity_from(schema, control, &mut ReferenceWork { control, work })
        .await
}

#[cfg(test)]
mod bound_identity_tests {
    #[test]
    fn malformed_bound_names_yield_while_decoding_and_keep_the_admitted_original_diagnostic() {
        use uqa_core::{
            image_io::{ImageDecodeWindow, ImageDecoder},
            memory::{MemoryBudget, ProductionControl},
            CancellationToken,
        };
        let original = CancellationToken::new();
        let memory = MemoryBudget::new(1 << 20);
        let name = format!("\"{}", "資料".repeat(8_192));
        let expected = format!("internal error: decode bound relation `{name}`: unterminated quoted relation name `{name}`");
        let source = original.clone();
        let mut reader = ImageDecoder::new(&memory, &original, move |mut reader| async move {
            let mut input = reader.input();
            let control = ProductionControl::new(input.memory, &source, input.cancellation);
            super::bound_relation_identity_with_work(&name, &control, &mut input).await
        })
        .unwrap();
        let mut polls = 0;
        let error = loop {
            polls += 1;
            match reader.advance(
                &mut std::io::empty(),
                ImageDecodeWindow { bytes: 1, steps: 1 },
            ) {
                Err(error) => break error,
                Ok(None) => assert!(polls < 20_000),
                Ok(Some(_)) => panic!("unterminated reference accepted"),
            }
        };
        assert!(polls > 16);
        assert_eq!(error.to_string(), expected);
        assert_eq!(error.sqlstate(), Some("XX000"));
        assert!(matches!(error.primary(), crate::SQLError::Internal(_)));
        drop(reader);
        assert!(memory.used() >= expected.len() - "internal error: ".len());
        drop(error);
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn controlled_bound_identity_retains_admission_and_original_cancellation() {
        use uqa_core::{
            memory::{MemoryBudget, ProductionControl},
            CancellationToken,
        };
        let memory = MemoryBudget::new(4096);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&memory, &original, &invoking);
        let relation = super::bound_relation_identity_with_control(
            "\"quoted\"\"schema\".\"quoted\"\"table\"",
            &control,
        )
        .unwrap();
        assert_eq!(relation.schema, "quoted\"schema");
        assert_eq!(relation.name, "quoted\"table");
        assert!(memory.used() > 0);
        drop(relation);
        assert_eq!(memory.used(), 0);
        let empty = MemoryBudget::new(0);
        assert!(super::bound_relation_identity_with_control(
            "public.items",
            &ProductionControl::new(&empty, &original, &invoking)
        )
        .is_err());
        original.cancel();
        assert!(super::bound_relation_identity_with_control("public.items", &control).is_err());
        assert_eq!(memory.used(), 0);
    }

    #[test]
    fn bound_identity_requires_a_schema_and_keeps_quoted_names_and_schema_aliases() {
        for (input, schema, name) in [
            ("public.items", "public", "items"),
            ("pg_temp.items", "pg_temp", "items"),
            (
                "\"other.schema\".\"odd.table\"",
                "other.schema",
                "odd.table",
            ),
        ] {
            assert_eq!(
                super::bound_relation_identity(input).unwrap(),
                uqa_core::RelationIdentity::new(schema, name)
            );
        }
        let error = super::bound_relation_identity("items").unwrap_err();
        assert_eq!(
            error.to_string(),
            "internal error: bound query contains non-canonical relation reference `items`"
        );
        assert!(super::bound_relation_identity("a.b.c").is_err());
    }
}
