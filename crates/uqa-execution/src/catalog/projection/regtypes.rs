//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog-backed `reg*` input/output and type-name resolution.

mod alias_constants;
mod collations;
mod format_type;
pub(super) use format_type::identity_type;
pub(super) mod input;
pub(crate) use alias_constants::AliasConstantOutput;
pub(super) use collations::collation_name_for_address;
pub(crate) use collations::{append_key_collation, format_expression_collation};
pub use collations::{
    resolve_expression_collation_oid, resolve_expression_collation_oid_with_control,
    resolve_regcollation_oid,
};
pub use input::{resolve_oid_alias_input_with_control, resolved_relation_dependency_with_control};
pub mod relation_oid;
mod row_types;
pub use format_type::{format_type_name, format_type_name_with_control, format_type_value};
use relation_oid::lookup_regclass_oid;
pub use relation_oid::resolve_bound_regclass_oid;
pub use row_types::{
    format_type_object, resolve_type_object_oid, row_type_relation, type_object_array_element,
};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use uqa_core::Value;
use uqa_sql::ast::ColumnType;
use uqa_sql::catalog::regobject::{numeric_regobject_oid, NumericRegobjectOid};
use uqa_sql::catalog::resolution::{CatalogRelationKind, RelationKind};
use uqa_sql::{ResultRow, SQLError};

use crate::catalog::context::CatalogContext;
use crate::catalog::{CatalogReadView, RelationNameResolution};

use super::pg_catalog::build_pg_type_without_defaults;
use super::pg_namespace::build_pg_namespace;
use super::pg_proc::visit_routine_signatures;
use super::relation_catalog::relation_catalog_identities;

mod procedures;
mod type_names;
use procedures::{format_regproc, format_regprocedure, lookup_regprocedure_oid};
pub use procedures::{
    resolve_regprocedure_input_oid, routine_name_parts, routine_oid_for_arguments,
};

pub use type_names::{
    catalog_routine_type_oid, catalog_routine_type_oid_with_control, catalog_user_type_identity,
    catalog_user_type_identity_with_control, catalog_user_type_name_identity_from_input,
    catalog_user_type_name_with_control, named_type_exists, resolve_catalog_column_type,
    resolve_catalog_column_type_name_with_control, resolve_catalog_column_type_with_control,
    resolve_catalog_user_type_by_oid, resolve_catalog_user_type_by_oid_with_control,
    routine_type_name_identity_from_input, routine_variadic_array_from_input, CatalogEnumLabels,
    RoutineTypeNamespace,
};

fn cross_database_reference(name: &str) -> SQLError {
    SQLError::Unsupported(format!(
        "cross-database references are not implemented: {name}"
    ))
}

fn qualified_name_list(names: &[String]) -> String {
    names.join(".")
}

/// `parseDashOrOid`: `-` is the invalid OID and a string of digits is an OID `oidin` reads, which reports `22P02` for digits `strtoul` cannot read as one number and `22003` for a value past `uint32`; any other string is a name.
fn parse_dash_or_oid(input: &str) -> Result<Option<i64>, SQLError> {
    match numeric_regobject_oid(input) {
        NumericRegobjectOid::Valid(oid) => Ok(Some(oid)),
        NumericRegobjectOid::InvalidSyntax => Err(SQLError::Routine {
            sqlstate: "22P02".into(),
            message: format!("invalid input syntax for type oid: \"{input}\""),
        }),
        NumericRegobjectOid::OutOfRange => Err(SQLError::Routine {
            sqlstate: "22003".into(),
            message: format!("value \"{input}\" is out of range for type oid"),
        }),
        NumericRegobjectOid::NotNumeric => Ok(None),
    }
}

/// `regclassin` for a direct cast: the relation's OID, or the error the input function reports.
pub fn resolve_regclass_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<Option<i64>, SQLError> {
    relation_oid::regclass_input_oid(context, name).map(Some)
}

impl CatalogContext<'_> {
    /// Read the physical kind of the already bound identity from the statement's catalog.
    pub fn bound_relation_catalog_kind(
        &self,
        relation: &uqa_core::RelationIdentity,
        kind: RelationKind,
    ) -> Result<CatalogRelationKind, SQLError> {
        match kind {
            RelationKind::Index => {
                let catalog = self.catalog_read_view();
                super::pg_catalog::catalog_index_by_name(&catalog, relation)?
                    .map(|index| index.relkind)
                    .ok_or_else(|| SQLError::UnknownTable(relation.qualified_name()))
            }
            RelationKind::Table => {
                let catalog = self.catalog_read_view();
                let partitioned = catalog
                    .snapshot()
                    .tables
                    .get(relation)
                    .is_some_and(|table| table.hierarchy.partition_spec.is_some());
                Ok(kind.catalog_kind(partitioned))
            }
            other => Ok(other.catalog_kind(false)),
        }
    }
}

pub fn resolve_regclass_kind_by_oid(
    context: &CatalogContext<'_>,
    oid: i64,
) -> Result<Option<(String, String)>, SQLError> {
    Ok(regclass_catalog_kind_by_oid(context, oid)?
        .map(|(name, kind)| (name, kind.catalog_code().to_owned())))
}

pub(crate) fn regclass_catalog_kind_by_oid(
    context: &CatalogContext<'_>,
    oid: i64,
) -> Result<Option<(String, CatalogRelationKind)>, SQLError> {
    let catalog = context.catalog_read_view();
    let catalog = catalog.metadata_view();
    let resolution = context.session_execution_view().relation_name_resolution();
    Ok(relation_catalog_identities(&catalog, &resolution)?
        .into_iter()
        .find(|entry| entry.oid == oid)
        .map(|entry| (entry.relation.name, entry.kind)))
}

fn object_name(names: &[String]) -> Result<(Option<&str>, &str), SQLError> {
    match names {
        [local] => Ok((None, local)),
        [schema, local] => Ok((Some(schema), local)),
        [_, _, _] => Err(cross_database_reference(&qualified_name_list(names))),
        _ => Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: format!(
                "improper qualified name (too many dotted names): {}",
                qualified_name_list(names)
            ),
        }),
    }
}

fn type_in_schema<'a>(
    catalog: &'a RegtypeOutputCatalog,
    schema: &str,
    local: &str,
) -> Option<(i64, &'a RegtypeCatalogEntry)> {
    let namespace_oid = catalog
        .namespaces
        .iter()
        .find_map(|(oid, name)| (name == schema).then_some(*oid))?;
    let (oid, entry) = catalog
        .types
        .iter()
        .find(|(_, entry)| entry.namespace_oid == namespace_oid && entry.name == local)?;
    Some((*oid, entry))
}

/// Array syntax is applied after selecting the first visible base name, even when that name has no array type.
fn type_oid_for_dimensions(
    oid: i64,
    entry: &RegtypeCatalogEntry,
    array_dimensions: usize,
) -> Option<i64> {
    if array_dimensions == 0 {
        return Some(oid);
    }
    (entry.array_oid != 0).then_some(entry.array_oid)
}

fn parsed_regtype_oid(
    context: &CatalogContext<'_>,
    catalog: &RegtypeOutputCatalog,
    parsed: &uqa_sql::ParsedRegtypeName,
) -> Result<Option<i64>, SQLError> {
    let (schema, local) = object_name(&parsed.names)?;
    if let Some(schema) = schema {
        let temporary_schema;
        let schema = if schema == uqa_sql::catalog::temporary_namespace::TEMPORARY_SCHEMA_ALIAS {
            temporary_schema = context.session.temporary_schema_name();
            temporary_schema.as_str()
        } else {
            schema
        };
        if context.schema_security_for_privilege(schema).is_none() {
            return Err(SQLError::Routine {
                sqlstate: "3F000".into(),
                message: format!("schema \"{schema}\" does not exist"),
            });
        }
        context.require_schema_privilege(
            schema,
            &context.current_role(),
            crate::catalog::security::schema::SchemaACLPrivilege::Usage,
        )?;
        return Ok(
            type_in_schema(catalog, schema, local).and_then(|(oid, entry)| {
                type_oid_for_dimensions(oid, entry, parsed.array_dimensions)
            }),
        );
    }
    for schema in context
        .current_schema_names(true)
        .map_err(|error| SQLError::Internal(error.to_string()))?
    {
        if let Some((oid, entry)) = type_in_schema(catalog, &schema, local) {
            return Ok(type_oid_for_dimensions(oid, entry, parsed.array_dimensions));
        }
    }
    Ok(None)
}

pub fn resolve_regprocedure_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<Option<i64>, String> {
    lookup_regprocedure_oid(context, name).map_err(|error| error.to_string())
}

/// `to_regproc`: `NULL` where `regprocin` would reject the name.
fn lookup_regproc_oid(context: &CatalogContext<'_>, name: &str) -> Result<Option<i64>, SQLError> {
    match resolve_regproc_input_oid(context, name) {
        Ok(oid) => Ok(Some(oid)),
        Err(SQLError::Routine { sqlstate, .. })
            if matches!(
                sqlstate.as_str(),
                "22P02" | "22003" | "42602" | "42883" | "42725" | "3F000"
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Unqualified routines and operators never search temporary schemas.
fn callable_schemas(names: &[String], qualified: bool) -> impl Iterator<Item = &String> {
    names.iter().filter(move |name| {
        qualified || !uqa_sql::catalog::temporary_namespace::is_temporary_schema_name(name)
    })
}

/// `regprocin`: a routine name, optionally qualified, that names exactly one routine the search path finds.
pub fn resolve_regproc_input_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<i64, SQLError> {
    let input_error = |sqlstate: &str, message: String| SQLError::Routine {
        sqlstate: sqlstate.into(),
        message,
    };
    if let Some(oid) = parse_dash_or_oid(name)? {
        return Ok(oid);
    }
    let names = uqa_sql::parse_regobject_name(name)
        .ok_or_else(|| input_error("42602", "invalid name syntax".into()))?;
    let (schema, local) = object_name(&names)?;
    let catalog = regtype_output_catalog(context)?;
    let namespace_oid = |schema: &str| {
        catalog
            .namespaces
            .iter()
            .find_map(|(oid, name)| (name == schema).then_some(*oid))
    };
    let mut visible = BTreeMap::<Vec<i64>, i64>::new();
    if let Some(schema) = schema {
        let namespace = namespace_oid(schema)
            .ok_or_else(|| input_error("3F000", format!("schema \"{schema}\" does not exist")))?;
        for (oid, entry) in &catalog.procs {
            if entry.namespace_oid == namespace && entry.name == *local {
                visible.entry(entry.argument_types.clone()).or_insert(*oid);
            }
        }
    } else {
        // A routine hides one with the same arguments later in the search path.
        for schema in callable_schemas(&context.current_schema_names(true)?, false) {
            let Some(namespace) = namespace_oid(schema) else {
                continue;
            };
            for (oid, entry) in &catalog.procs {
                if entry.namespace_oid == namespace && entry.name == *local {
                    visible.entry(entry.argument_types.clone()).or_insert(*oid);
                }
            }
        }
    }
    let mut matches = visible.into_values();
    match (matches.next(), matches.next()) {
        (Some(oid), None) => Ok(oid),
        (None, _) => Err(input_error(
            "42883",
            format!("function \"{name}\" does not exist"),
        )),
        (Some(_), Some(_)) => Err(input_error(
            "42725",
            format!("more than one function named \"{name}\""),
        )),
    }
}

fn lookup_regnamespace_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<Option<i64>, SQLError> {
    match numeric_regobject_oid(name) {
        NumericRegobjectOid::Valid(oid) => return Ok(Some(oid)),
        NumericRegobjectOid::InvalidSyntax | NumericRegobjectOid::OutOfRange => return Ok(None),
        NumericRegobjectOid::NotNumeric => {}
    }
    let Some(names) = uqa_sql::parse_regobject_name(name) else {
        return Ok(None);
    };
    let [name] = names.as_slice() else {
        return Ok(None);
    };
    let catalog = regtype_output_catalog(context)?;
    Ok(catalog
        .namespaces
        .iter()
        .find_map(|(oid, schema)| (schema == name).then_some(*oid)))
}

pub fn resolve_regnamespace_oid(
    context: &CatalogContext<'_>,
    input: &str,
) -> Result<Option<i64>, SQLError> {
    if let Some(oid) = parse_dash_or_oid(input)? {
        return Ok(Some(oid));
    }
    let names = uqa_sql::parse_regobject_name(input).ok_or_else(|| SQLError::Routine {
        sqlstate: "42602".into(),
        message: "invalid name syntax".into(),
    })?;
    let [name] = names.as_slice() else {
        return Err(SQLError::Routine {
            sqlstate: "42602".into(),
            message: "invalid name syntax".into(),
        });
    };
    let catalog = regtype_output_catalog(context)?;
    catalog
        .namespaces
        .iter()
        .find_map(|(oid, schema)| (schema == name).then_some(*oid))
        .map(Some)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "3F000".into(),
            message: format!("schema \"{}\" does not exist", name.replace('"', "\"\"")),
        })
}

/// Inspect an undefined catalog identity without claiming a SQL value layout.
pub fn shell_type_oid(context: &CatalogContext<'_>, name: &str) -> Result<Option<u32>, SQLError> {
    let Some(parsed) = uqa_sql::parse_regtype_name(name)? else {
        return Ok(None);
    };
    let catalog = regtype_output_catalog(context)?;
    Ok(parsed_regtype_oid(context, &catalog, &parsed)?
        .filter(|oid| {
            catalog
                .types
                .get(oid)
                .is_some_and(|entry| !entry.is_defined)
        })
        .and_then(|oid| u32::try_from(oid).ok()))
}

pub fn resolve_regtype_oid(
    context: &CatalogContext<'_>,
    name: &str,
) -> Result<Option<i64>, SQLError> {
    resolve_oid_alias_input_with_control(
        context,
        &ColumnType::Regtype,
        name,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

enum ParsedRegroleInput {
    Oid(i64),
    Name(String),
}

fn parse_regrole_input(input: &str) -> Result<ParsedRegroleInput, SQLError> {
    if let Some(oid) = parse_dash_or_oid(input)? {
        return Ok(ParsedRegroleInput::Oid(oid));
    }
    let names = uqa_sql::parse_regobject_name(input).ok_or_else(|| SQLError::Routine {
        sqlstate: "42602".into(),
        message: "invalid name syntax".into(),
    })?;
    let [name] = names.as_slice() else {
        return Err(SQLError::Routine {
            sqlstate: "42602".into(),
            message: "invalid name syntax".into(),
        });
    };
    Ok(ParsedRegroleInput::Name(name.clone()))
}

pub fn resolve_regrole_oid(
    context: &CatalogContext<'_>,
    input: &str,
) -> Result<Option<i64>, SQLError> {
    match parse_regrole_input(input)? {
        ParsedRegroleInput::Oid(oid) => Ok(Some(oid)),
        ParsedRegroleInput::Name(name) => {
            let catalog = context.catalog_read_view();
            let oid = catalog
                .roles()
                .find_map(|role| (role.name == name).then_some(role.oid));
            oid.map(Some).ok_or_else(|| SQLError::Routine {
                sqlstate: "42704".into(),
                message: format!("role \"{}\" does not exist", name.replace('"', "\"\"")),
            })
        }
    }
}

fn lookup_regrole_oid(context: &CatalogContext<'_>, name: &str) -> Result<Option<i64>, SQLError> {
    match resolve_regrole_oid(context, name) {
        Ok(oid) => Ok(oid),
        Err(SQLError::Routine { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn resolve_regobject_oid(
    context: &CatalogContext<'_>,
    ty: &ColumnType,
    name: &str,
) -> Result<Option<i64>, SQLError> {
    match ty {
        ColumnType::Regoper
        | ColumnType::Regoperator
        | ColumnType::Regconfig
        | ColumnType::Regdictionary => {
            match resolve_oid_alias_input_with_control(
                context,
                ty,
                name,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            ) {
                Err(error)
                    if matches!(
                        error.sqlstate(),
                        Some(
                            "22P02"
                                | "22003"
                                | "42602"
                                | "42883"
                                | "42725"
                                | "42704"
                                | "42P02"
                                | "54023"
                        )
                    ) =>
                {
                    Ok(None)
                }
                result => result,
            }
        }
        ColumnType::Regproc => lookup_regproc_oid(context, name),
        ColumnType::Regprocedure => lookup_regprocedure_oid(context, name),
        ColumnType::Regclass => lookup_regclass_oid(context, name),
        ColumnType::Regnamespace => lookup_regnamespace_oid(context, name),
        ColumnType::Regcollation => collations::lookup_regcollation_oid(context, name),
        ColumnType::Regrole => lookup_regrole_oid(context, name),
        ColumnType::Regtype => match parse_dash_or_oid(name).and_then(|oid| {
            if oid.is_some() {
                Ok(oid)
            } else {
                input::lookup_type(
                    context,
                    name,
                    &uqa_core::memory::ProductionControl::uncontrolled(),
                )
            }
        }) {
            Err(SQLError::Routine { sqlstate, .. })
                if matches!(sqlstate.as_str(), "3F000" | "22P02" | "22003" | "42704") =>
            {
                Ok(None)
            }
            result => result,
        },
        _ => Err(SQLError::Internal(format!(
            "unsupported regobject lookup type `{}`",
            ty.sql_name()
        ))),
    }
}

fn catalog_int(row: &ResultRow, column: &str) -> Option<i64> {
    match row.get(column) {
        Some(Value::Int(value)) => Some(*value),
        _ => None,
    }
}

fn catalog_str<'a>(row: &'a ResultRow, column: &str) -> Option<&'a str> {
    match row.get(column) {
        Some(Value::Str(value) | Value::FixedChar(value)) => Some(value),
        _ => None,
    }
}

#[derive(Debug)]
struct RegtypeCatalogEntry {
    name: String,
    namespace_oid: i64,
    overloaded: bool,
    argument_types: Vec<i64>,
    array_oid: i64,
    element_oid: i64,
    /// `pg_type.typlen`; zero for relations and routines.
    length: i64,
    is_defined: bool,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    static OUTPUT_METADATA_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One immutable catalog snapshot shared by every `reg*` value formatted until catalog state changes.
#[derive(Debug)]
#[cfg_attr(test, derive(Default))]
pub struct RegtypeOutputCatalog {
    text_search: uqa_core::memory::RetainedValue<
        uqa_sql::catalog::text_search::definitions::TextSearchDefinitions,
    >,
    operators: uqa_core::memory::RetainedValue<uqa_sql::catalog::operators::declared::Operators>,
    collations: uqa_core::memory::RetainedValue<
        uqa_sql::catalog::collations::registry::CollationDefinitions,
    >,
    namespaces: BTreeMap<i64, String>,
    classes: BTreeMap<i64, RegtypeCatalogEntry>,
    procs: BTreeMap<i64, RegtypeCatalogEntry>,
    proc_names_by_namespace: BTreeMap<i64, BTreeSet<String>>,
    types: BTreeMap<i64, RegtypeCatalogEntry>,
    dependencies: super::dependencies::DependencyCatalogCache,
}

impl RegtypeOutputCatalog {
    fn build(context: &CatalogContext<'_>) -> Result<Self, SQLError> {
        let catalog = context.catalog_read_view();
        let catalog = catalog.metadata_view();
        // Output functions read catalog rows, which name relations canonically; they need no privilege on their schemas, as `regclassout` and `regtypeout` do not.
        let mut resolution = context.session_execution_view().relation_name_resolution();
        resolution.set_lookup_mode(crate::catalog::RelationLookupMode::Bound);
        let classes = relation_catalog_identities(&catalog, &resolution)?
            .into_iter()
            .map(|entry| {
                (
                    entry.oid,
                    RegtypeCatalogEntry {
                        name: entry.relation.name,
                        namespace_oid: super::helpers::oids::namespace_oid(
                            &catalog,
                            &entry.relation.schema,
                        ),
                        overloaded: false,
                        argument_types: Vec::new(),
                        array_oid: 0,
                        element_oid: 0,
                        length: 0,
                        is_defined: true,
                    },
                )
            })
            .collect();
        Self::assemble(&catalog, &resolution, classes)
    }

    /// The catalog without its relations, for the output of `regtype`, `regproc`, `regprocedure` and `regnamespace` constants where a catalog view and the session's name resolution are at hand without a catalog context.
    pub(crate) fn without_relations(
        catalog: &CatalogReadView,
        resolution: &RelationNameResolution,
    ) -> Result<Arc<Self>, SQLError> {
        catalog
            .snapshot
            .alias_output
            .get_or_try_init(|| {
                let catalog = catalog.metadata_view();
                let mut resolution = resolution.clone();
                resolution.set_lookup_mode(crate::catalog::RelationLookupMode::Bound);
                Self::assemble(&catalog, &resolution, BTreeMap::new()).map(Arc::new)
            })
            .cloned()
    }

    fn assemble(
        catalog: &CatalogReadView,
        resolution: &RelationNameResolution,
        classes: BTreeMap<i64, RegtypeCatalogEntry>,
    ) -> Result<Self, SQLError> {
        #[cfg(test)]
        OUTPUT_METADATA_BUILDS.set(OUTPUT_METADATA_BUILDS.get() + 1);
        let namespaces = build_pg_namespace(catalog)?
            .into_iter()
            .filter_map(|row| {
                Some((
                    catalog_int(&row, "oid")?,
                    catalog_str(&row, "nspname")?.to_string(),
                ))
            })
            .collect();
        let mut procs = BTreeMap::new();
        let mut proc_names_by_namespace = BTreeMap::<i64, BTreeSet<String>>::new();
        let mut overloaded = BTreeMap::<i64, BTreeSet<String>>::new();
        visit_routine_signatures(catalog, |oid, namespace_oid, name, argument_types| {
            let names = proc_names_by_namespace.entry(namespace_oid).or_default();
            if !names.insert(name.clone()) {
                overloaded
                    .entry(namespace_oid)
                    .or_default()
                    .insert(name.clone());
            }
            procs.insert(
                oid,
                RegtypeCatalogEntry {
                    name,
                    namespace_oid,
                    overloaded: false,
                    argument_types,
                    array_oid: 0,
                    element_oid: 0,
                    length: 0,
                    is_defined: true,
                },
            );
        })?;
        for entry in procs.values_mut() {
            entry.overloaded = overloaded
                .get(&entry.namespace_oid)
                .is_some_and(|names| names.contains(&entry.name));
        }

        let types = build_pg_type_without_defaults(catalog, resolution)?
            .into_iter()
            .filter_map(|row| {
                Some((
                    catalog_int(&row, "oid")?,
                    RegtypeCatalogEntry {
                        name: catalog_str(&row, "typname")?.to_string(),
                        namespace_oid: catalog_int(&row, "typnamespace")?,
                        overloaded: false,
                        argument_types: Vec::new(),
                        array_oid: catalog_int(&row, "typarray").unwrap_or(0),
                        element_oid: catalog_int(&row, "typelem").unwrap_or(0),
                        length: catalog_int(&row, "typlen").unwrap_or(0),
                        is_defined: row.get("typisdefined") == Some(&Value::Bool(true)),
                    },
                ))
            })
            .collect();
        Ok(Self {
            operators: catalog.snapshot().definitions.operators.clone(),
            text_search: catalog
                .snapshot()
                .definitions
                .text_search_definitions
                .clone(),
            collations: catalog.snapshot().definitions.collation_definitions.clone(),
            namespaces,
            classes,
            procs,
            proc_names_by_namespace,
            types,
            dependencies: crate::catalog::projection::DependencyCatalogCache::default(),
        })
    }
}

impl RegtypeOutputCatalog {
    /// The OID of the namespace named `name`.
    fn namespace_oid(&self, name: &str) -> Option<i64> {
        self.namespaces
            .iter()
            .find_map(|(oid, schema)| (schema == name).then_some(*oid))
    }
}

/// The namespaces the output functions treat as visible: `current_schemas(true)` for routine names, as `regprocout` and `regprocedureout` test a function's visibility, and the search path for type names, as `format_type` tests a type's.
pub(crate) struct OutputVisibility {
    schemas: Vec<String>,
    temporary_schema: String,
}

impl OutputVisibility {
    fn from_context(context: &CatalogContext<'_>) -> Result<Self, SQLError> {
        Ok(Self {
            schemas: context.current_schema_names(true)?,
            temporary_schema: context.session.temporary_schema_name(),
        })
    }

    fn from_resolution(catalog: &CatalogReadView, resolution: &RelationNameResolution) -> Self {
        Self {
            temporary_schema: resolution.temporary_schema.clone(),
            schemas: crate::catalog::namespaces::current_schema_names(
                catalog,
                resolution,
                &resolution.current_user,
                true,
            ),
        }
    }
}

/// Object descriptions share the same retained dependency generation as virtual catalog rows.
pub(crate) fn catalog_dependencies(
    context: &CatalogContext<'_>,
) -> Result<Arc<super::CatalogDependencies>, SQLError> {
    // Preserve output-metadata validation before object-description dependency analysis.
    let output = regtype_output_catalog(context)?;
    output.dependencies.get_or_try_init(|| {
        let view = context.catalog_read_view();
        let resolution = context.session_execution_view().relation_name_resolution();
        super::dependencies::retained_dependencies(context, &view, &resolution)
    })
}

fn regtype_output_catalog(
    context: &CatalogContext<'_>,
) -> Result<Arc<RegtypeOutputCatalog>, SQLError> {
    context
        .cache
        .get_or_try_init(|| RegtypeOutputCatalog::build(context))
}

pub(super) fn relation_identity_by_oid(
    context: &CatalogContext<'_>,
    oid: i64,
) -> Result<Option<uqa_core::RelationIdentity>, SQLError> {
    let catalog = regtype_output_catalog(context)?;
    Ok(catalog.classes.get(&oid).and_then(|entry| {
        catalog
            .namespaces
            .get(&entry.namespace_oid)
            .map(|schema| uqa_core::RelationIdentity::new(schema, &entry.name))
    }))
}

/// The type whose privileges govern `oid`: generated arrays use their element, and a multirange uses its associated range, as `pg_type_aclmask` does. `None` when no type has the OID.
pub fn type_privilege_oid(context: &CatalogContext<'_>, oid: i64) -> Result<Option<i64>, SQLError> {
    let catalog = regtype_output_catalog(context)?;
    let Some(entry) = catalog.types.get(&oid) else {
        return Ok(None);
    };
    let governing = if catalog
        .types
        .get(&entry.element_oid)
        .is_some_and(|element| element.array_oid == oid)
    {
        entry.element_oid
    } else {
        oid
    };
    Ok(Some(
        context
            .catalog_read_view()
            .ranges()
            .find(|definition| i64::from(definition.multirange.oid) == governing)
            .map_or(governing, |definition| i64::from(definition.oid)),
    ))
}

/// Membership for a stored OID alias uses the defining catalog snapshot, including objects outside the search path.
pub(super) fn oid_alias_target_exists(
    context: &CatalogContext<'_>,
    class: u32,
    oid: i64,
) -> Result<bool, SQLError> {
    use uqa_sql::catalog::dependencies::{
        COLLATION_CLASS, NAMESPACE_CLASS, PROCEDURE_CLASS, RELATION_CLASS, TYPE_CLASS,
    };
    let catalog = regtype_output_catalog(context)?;
    Ok(match class {
        RELATION_CLASS => catalog.classes.contains_key(&oid),
        PROCEDURE_CLASS => catalog.procs.contains_key(&oid),
        uqa_sql::catalog::dependencies::OPERATOR_CLASS => u32::try_from(oid)
            .ok()
            .and_then(|id| {
                context
                    .catalog_read_view()
                    .operator_by_oid(id)
                    .map(|row| row.oid)
            })
            .is_some(),
        TYPE_CLASS => catalog.types.contains_key(&oid),
        uqa_sql::catalog::dependencies::TEXT_SEARCH_CONFIG_CLASS
        | uqa_sql::catalog::dependencies::TEXT_SEARCH_DICTIONARY_CLASS => u32::try_from(oid)
            .is_ok_and(|id| {
                catalog
                    .text_search
                    .object(uqa_sql::catalog::dependencies::ObjectAddress::whole(
                        class, id,
                    ))
                    .is_some()
            }),
        NAMESPACE_CLASS => catalog.namespaces.contains_key(&oid),
        COLLATION_CLASS => u32::try_from(oid)
            .ok()
            .and_then(|oid| catalog.collations.collation(oid))
            .is_some(),
        _ => {
            return Err(SQLError::Internal(format!(
                "no OID alias for catalog {class}"
            )))
        }
    })
}

/// Catalog membership is independent of whether a SQL value carrier represents the type.
pub fn type_oid_exists(context: &CatalogContext<'_>, oid: u32) -> Result<bool, SQLError> {
    oid_alias_target_exists(
        context,
        uqa_sql::catalog::dependencies::TYPE_CLASS,
        i64::from(oid),
    )
}

pub fn routine_oid_exists(context: &CatalogContext<'_>, oid: i64) -> Result<bool, SQLError> {
    oid_alias_target_exists(
        context,
        uqa_sql::catalog::dependencies::PROCEDURE_CLASS,
        oid,
    )
}

fn namespace_name(catalog: &RegtypeOutputCatalog, oid: i64) -> Option<&str> {
    catalog.namespaces.get(&oid).map(String::as_str)
}

fn qualified_name(schema: &str, local: &str) -> String {
    format!(
        "{}.{}",
        uqa_sql::expr::quote_ident(schema),
        uqa_sql::expr::quote_ident(local)
    )
}

fn format_regclass(
    context: &CatalogContext<'_>,
    catalog: &RegtypeOutputCatalog,
    oid: i64,
) -> Result<Option<String>, SQLError> {
    let (schema, local) = if let Some(relation) =
        uqa_sql::catalog::SystemRelation::all().find(|relation| relation.oid() == oid)
    {
        (relation.namespace(), relation.name())
    } else {
        let Some(entry) = catalog.classes.get(&oid) else {
            return Ok(None);
        };
        let Some(schema) = namespace_name(catalog, entry.namespace_oid) else {
            return Ok(None);
        };
        (schema, entry.name.as_str())
    };
    let view = context
        .catalog
        .bind_query_reads(context.catalog_read_view())?;
    if view.contains_graph(schema) {
        view.graph_label_identity(schema, local)?;
    }
    let resolution = context.session_execution_view().relation_name_resolution();
    let visible = input::relations::find(
        &view,
        &resolution,
        crate::catalog::RelationLookupMode::Dynamic,
        true,
        None,
        local,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    Ok(Some(if visible == Some(oid) {
        uqa_sql::expr::quote_ident(local)
    } else {
        qualified_name(schema, local)
    }))
}

fn pg_catalog_type_output(typname: &str) -> String {
    if let Some(element) = typname.strip_prefix('_') {
        return format!("{}[]", pg_catalog_type_output(element));
    }
    if let Some(ty) = uqa_sql::catalog::type_metadata::builtin_scalar_type_by_name(typname) {
        return ty.regtype_name();
    }
    ColumnType::from_sql_name(typname).map_or_else(
        |_| uqa_sql::expr::quote_ident(typname),
        |ty| ty.regtype_name(),
    )
}

fn format_operator(
    visibility: &OutputVisibility,
    catalog: &RegtypeOutputCatalog,
    ty: &ColumnType,
    oid: i64,
) -> Option<String> {
    let operators = crate::catalog::operators::OperatorRows {
        local: &catalog.operators,
        bootstrap: catalog
            .namespace_oid(uqa_sql::catalog::VirtualRelation::PgOperator.namespace())?,
    };
    let row = operators.get(u32::try_from(oid).ok()?)?;
    let exact = matches!(ty, ColumnType::Regoperator);
    let visible = operators
        .visible(
            row,
            &visibility.schemas,
            |schema| catalog.namespace_oid(schema),
            exact,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .expect("ordinary operator output cannot be cancelled");
    let name = if visible {
        row.name.to_owned()
    } else {
        let schema = namespace_name(catalog, row.namespace)?;
        format!("{}.{}", uqa_sql::expr::quote_ident(schema), row.name)
    };
    if !exact {
        return Some(name);
    }
    let operand = |oid: u32| {
        if oid == 0 {
            Some("NONE".to_owned())
        } else {
            format_regtype(visibility, catalog, i64::from(oid))
        }
    };
    Some(format!(
        "{name}({},{})",
        operand(row.left)?,
        operand(row.right)?
    ))
}

fn format_regtype(
    visibility: &OutputVisibility,
    catalog: &RegtypeOutputCatalog,
    oid: i64,
) -> Option<String> {
    format_type_spelling(visibility, catalog, oid, false)
}

fn format_catalog_identifier(
    visibility: &OutputVisibility,
    catalog: &RegtypeOutputCatalog,
    oid: i64,
) -> Option<String> {
    format_type_spelling(visibility, catalog, oid, true)
}

fn format_type_spelling(
    visibility: &OutputVisibility,
    catalog: &RegtypeOutputCatalog,
    oid: i64,
    catalog_identifier: bool,
) -> Option<String> {
    let entry = catalog.types.get(&oid)?;
    if catalog
        .types
        .get(&entry.element_oid)
        .is_some_and(|element| element.array_oid == oid)
    {
        return format_type_spelling(visibility, catalog, entry.element_oid, catalog_identifier)
            .map(|name| format!("{name}[]"));
    }
    let schema = namespace_name(catalog, entry.namespace_oid)?;
    let local = if schema == "pg_catalog" && !catalog_identifier {
        pg_catalog_type_output(&entry.name)
    } else {
        uqa_sql::expr::quote_ident(&entry.name)
    };
    let visible_schema = visibility.schemas.iter().find(|candidate_schema| {
        catalog
            .namespace_oid(candidate_schema)
            .is_some_and(|namespace| {
                catalog.types.values().any(|candidate| {
                    candidate.namespace_oid == namespace && candidate.name == entry.name
                })
            })
    });
    let visible = visible_schema.map(String::as_str) == Some(schema);
    // SQL keyword aliases resolve to the builtin namespace even when a same-name catalog identifier is shadowed.
    let keyword_alias = !catalog_identifier
        && !visible
        && schema == "pg_catalog"
        && uqa_sql::parse_regtype_name(&local)
            .ok()
            .flatten()
            .is_some_and(|parsed| parsed.names == ["pg_catalog", entry.name.as_str()]);
    Some(if visible || keyword_alias {
        local
    } else {
        format!("{}.{}", uqa_sql::expr::quote_ident(schema), local)
    })
}

pub(super) fn type_identity(
    context: &CatalogContext<'_>,
    oid: u32,
) -> Result<Option<(String, String, String)>, SQLError> {
    let catalog = regtype_output_catalog(context)?;
    let Some(entry) = catalog.types.get(&i64::from(oid)) else {
        return Ok(None);
    };
    let Some(schema) = namespace_name(&catalog, entry.namespace_oid) else {
        return Ok(None);
    };
    Ok(Some((
        schema.to_owned(),
        entry.name.clone(),
        identity_type(context, oid)?,
    )))
}

pub(super) fn routine_identity(
    context: &CatalogContext<'_>,
    oid: u32,
) -> Result<Option<(String, String, Vec<String>)>, SQLError> {
    let catalog = regtype_output_catalog(context)?;
    let Some(entry) = catalog.procs.get(&i64::from(oid)) else {
        return Ok(None);
    };
    let Some(schema) = namespace_name(&catalog, entry.namespace_oid) else {
        return Ok(None);
    };
    let arguments = entry
        .argument_types
        .iter()
        .map(|oid| {
            let operand = u32::try_from(*oid)
                .map_err(|_| SQLError::Internal("invalid routine argument type".into()))?;
            identity_type(context, operand)
        })
        .collect::<Result<_, SQLError>>()?;
    Ok(Some((schema.to_owned(), entry.name.clone(), arguments)))
}

fn format_regrole(context: &CatalogContext<'_>, oid: i64) -> Option<String> {
    let catalog = context.catalog_read_view();
    let name = catalog
        .roles()
        .find_map(|role| (role.oid == oid).then(|| uqa_sql::expr::quote_ident(&role.name)));
    name
}

pub fn resolve_regtype_output(
    context: &CatalogContext<'_>,
    ty: &ColumnType,
    oid: i64,
) -> Result<Option<String>, String> {
    if !matches!(
        ty,
        ColumnType::Regproc
            | ColumnType::Regprocedure
            | ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regclass
            | ColumnType::Regcollation
            | ColumnType::Regconfig
            | ColumnType::Regdictionary
            | ColumnType::Regnamespace
            | ColumnType::Regrole
            | ColumnType::Regtype
    ) {
        return Ok(None);
    }
    let catalog = regtype_output_catalog(context).map_err(|error| error.to_string())?;
    let visibility = OutputVisibility::from_context(context).map_err(|error| error.to_string())?;
    let output = match ty {
        ColumnType::Regoper | ColumnType::Regoperator => {
            Ok(format_operator(&visibility, &catalog, ty, oid))
        }
        ColumnType::Regproc => Ok(format_regproc(&visibility, &catalog, oid)),
        ColumnType::Regprocedure => Ok(format_regprocedure(&visibility, &catalog, oid)),
        ColumnType::Regclass => format_regclass(context, &catalog, oid),
        ColumnType::Regconfig | ColumnType::Regdictionary => {
            Ok(catalog.format_search_object(&visibility, ty, oid))
        }
        ColumnType::Regcollation => Ok(collations::format_regcollation(
            &catalog.collations,
            &visibility,
            oid,
        )),
        ColumnType::Regnamespace => {
            Ok(namespace_name(&catalog, oid).map(uqa_sql::expr::quote_ident))
        }
        ColumnType::Regrole => Ok(format_regrole(context, oid)),
        ColumnType::Regtype => Ok(format_regtype(&visibility, &catalog, oid)),
        _ => unreachable!(),
    };
    output.map_err(|error| error.to_string())
}

impl RegtypeOutputCatalog {
    fn format_search_object(
        &self,
        visibility: &OutputVisibility,
        ty: &ColumnType,
        oid: i64,
    ) -> Option<String> {
        let kind = uqa_sql::ast::TextSearchObjectKind::from_oid_alias(ty)?;
        let id = u32::try_from(oid).ok()?;
        let object = self.text_search.object(kind.address(id))?;
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        let visible = input::namespaced::object_search_path(
            &visibility.schemas,
            &visibility.temporary_schema,
        )
        .find_map(|schema| {
            self.text_search
                .named_oid(kind, schema, object.name, &control)
                .expect("uncontrolled catalog lookup")
        });
        Some(if visible == Some(id) {
            uqa_sql::expr::quote_ident(object.name)
        } else {
            qualified_name(object.schema, object.name)
        })
    }
}
