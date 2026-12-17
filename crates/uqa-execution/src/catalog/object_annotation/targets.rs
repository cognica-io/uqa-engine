//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind annotation targets to their catalog address and owner using the statement's current namespace.

use super::{error, AnnotatedObject, ObjectAnnotationContext};
use crate::{
    catalog::{
        context::CatalogContext,
        projection::{
            self,
            security_labels::{integer, object_rows, text},
        },
    },
    routines::targets::{RoutineTarget, RoutineTargets},
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{
        AlterRoutineKind, CatalogObjectTarget as Target, RelationPersistence,
        RoutineTarget as WrittenRoutine,
    },
    catalog::{
        dependencies::{
            DATABASE_CLASS, EVENT_TRIGGER_CLASS, LANGUAGE_CLASS, LARGE_OBJECT_CLASS,
            NAMESPACE_CLASS, PROCEDURE_CLASS, RELATION_CLASS, ROLE_CLASS, TABLESPACE_CLASS,
            TYPE_CLASS,
        },
        resolution::CatalogRelationKind,
        temporary_namespace::is_temporary_schema_name,
    },
    routines::{
        declaration::resolve_routine_identity_types,
        lifecycle::{routine_name_display, routine_signature_display},
        security::bound_routine_owner,
    },
    SQLError,
};

#[derive(Clone, Copy)]
pub(super) enum RelationAnnotation<'a> {
    Relation(uqa_sql::catalog::resolution::RelationKind),
    Column(&'a str),
}

impl RelationAnnotation<'_> {
    fn description(self) -> &'static str {
        match self {
            Self::Relation(kind) => kind.description(),
            Self::Column(_) => "column",
        }
    }

    fn accepts(self, relkind: CatalogRelationKind) -> bool {
        match self {
            Self::Column(_) => true,
            Self::Relation(kind) => {
                relkind == kind.catalog_kind(false) || relkind == kind.catalog_kind(true)
            }
        }
    }
}

pub(super) fn relation_spec(target: &Target) -> Option<(&str, RelationAnnotation<'_>)> {
    use uqa_sql::catalog::resolution::RelationKind;
    Some(match target {
        Target::Table(name) => (name, RelationAnnotation::Relation(RelationKind::Table)),
        Target::View(name) => (name, RelationAnnotation::Relation(RelationKind::View)),
        Target::MaterializedView(name) => (
            name,
            RelationAnnotation::Relation(RelationKind::MaterializedView),
        ),
        Target::ForeignTable(name) => (
            name,
            RelationAnnotation::Relation(RelationKind::ForeignTable),
        ),
        Target::Sequence(name) => (name, RelationAnnotation::Relation(RelationKind::Sequence)),
        Target::Column { relation, column } => (relation, RelationAnnotation::Column(column)),
        _ => return None,
    })
}

fn property(row: &uqa_sql::ResultRow, column: &str) -> Result<i64, SQLError> {
    integer(row, column)
        .ok_or_else(|| SQLError::Internal(format!("missing catalog property {column}")))
}

pub(super) fn relation(
    context: &CatalogContext<'_>,
    name: &str,
    target: RelationAnnotation<'_>,
) -> Result<(AnnotatedObject, String), SQLError> {
    let kind = target.description();
    let display = routine_name_display(name);
    let missing = || error("42P01", format!("relation \"{display}\" does not exist"));
    let oid = projection::resolve_regclass_oid(context, name)?.ok_or_else(missing)?;
    let catalog = context.catalog_read_view();
    let canonical = context
        .try_resolve_visible_relation_kind(name)?
        .map(|(name, _)| name);
    if let Some(canonical) = &canonical {
        let identity = RelationIdentity::from_legacy_name(canonical).map_err(SQLError::Internal)?;
        if let Some(table) = catalog.snapshot().tables.get(&identity) {
            if !target.accepts(
                uqa_sql::catalog::resolution::RelationKind::Table
                    .catalog_kind(table.hierarchy.partition_spec.is_some()),
            ) {
                return Err(wrong_relation(&identity.name, kind));
            }
            let mut object = AnnotatedObject::new(
                RELATION_CLASS,
                oid,
                kind,
                &identity.name,
                table.security.role_owner.oid,
            )?;
            object.persistence = table.persistence;
            object.incarnation = Some(table.object_id);
            if let RelationAnnotation::Column(column) = target {
                if let Some((index, def)) = table
                    .columns
                    .iter()
                    .enumerate()
                    .find(|(_, def)| def.name == column)
                {
                    object.address.sub_id = i32::from(
                        uqa_sql::catalog::relation_attributes::column_number(def, index)?,
                    );
                } else {
                    object.address.sub_id = attribute(context, oid, &display, column)?;
                }
            }
            return Ok((object, canonical.clone()));
        }
    }
    let fields = [
        "oid",
        "relkind",
        "relname",
        "relnamespace",
        "relowner",
        "relpersistence",
    ];
    let row = object_rows(context, "pg_catalog.pg_class", &fields)?
        .into_iter()
        .find(|row| integer(row, "oid") == Some(oid))
        .ok_or_else(missing)?;
    let local = text(&row, "relname").ok_or_else(missing)?;
    let code = text(&row, "relkind").ok_or_else(missing)?;
    let relkind = CatalogRelationKind::from_catalog_code(code)
        .ok_or_else(|| SQLError::Internal(format!("unknown pg_class.relkind {code}")))?;
    if !target.accepts(relkind) {
        return Err(wrong_relation(local, kind));
    }
    let mut object = AnnotatedObject::new(
        RELATION_CLASS,
        oid,
        kind,
        local,
        property(&row, "relowner")?,
    )?;
    if let RelationAnnotation::Column(column) = target {
        object.address.sub_id = attribute(context, oid, &display, column)?;
        object.unsupported_column_kind = matches!(
            relkind,
            CatalogRelationKind::Sequence
                | CatalogRelationKind::Index
                | CatalogRelationKind::PartitionedIndex
                | CatalogRelationKind::TOASTTable
        )
        .then_some(relkind);
    }
    object.persistence = match text(&row, "relpersistence") {
        Some("t") => RelationPersistence::Temporary,
        Some("u") => RelationPersistence::Unlogged,
        _ => RelationPersistence::Permanent,
    };
    let canonical = if let Some(name) = canonical {
        name
    } else {
        let namespace = projection::resolve_regtype_output(
            context,
            &uqa_sql::ColumnType::Regnamespace,
            property(&row, "relnamespace")?,
        )
        .map_err(SQLError::Internal)?
        .ok_or_else(missing)?;
        format!("{namespace}.{}", uqa_sql::expr::quote_ident(local))
    };
    Ok((object, canonical))
}

fn wrong_relation(name: &str, kind: &str) -> SQLError {
    error("42809", format!("\"{name}\" is not a {kind}"))
}

fn attribute(
    context: &CatalogContext<'_>,
    oid: i64,
    relation: &str,
    name: &str,
) -> Result<i32, SQLError> {
    let attrs = object_rows(
        context,
        "pg_catalog.pg_attribute",
        &["attrelid", "attname", "attnum", "attisdropped"],
    )?;
    attrs
        .iter()
        .find(|row| {
            integer(row, "attrelid") == Some(oid)
                && text(row, "attname") == Some(name)
                && row.get("attisdropped") != Some(&uqa_core::Value::Bool(true))
        })
        .and_then(|row| integer(row, "attnum"))
        .and_then(|id| i32::try_from(id).ok())
        .ok_or_else(|| {
            error(
                "42703",
                format!("column \"{name}\" of relation \"{relation}\" does not exist"),
            )
        })
}

fn extension(
    context: &ObjectAnnotationContext<'_>,
    name: &str,
) -> Result<AnnotatedObject, SQLError> {
    let catalog = context.catalog.catalog_read_view();
    let definitions = &catalog.snapshot().definitions;
    if let Some(installed) = definitions
        .packages
        .get(name)
        .and_then(|package| package.bootstrap())
    {
        return AnnotatedObject::new(
            uqa_sql::catalog::dependencies::EXTENSION_CLASS,
            i64::from(installed.oid),
            "extension",
            name,
            uqa_core::catalog_role::RoleIdentity::BOOTSTRAP.oid,
        );
    }
    catalog_tuple(name, definitions.installed_extensions.get(name), |row| {
        row.owner.oid
    })
}

fn role_target(context: &CatalogContext<'_>, name: &str) -> Result<AnnotatedObject, SQLError> {
    let catalog = context.catalog_read_view();
    let role = catalog
        .snapshot()
        .definitions
        .roles
        .get(name)
        .ok_or_else(|| missing("42704", "role", name))?;
    let mut object = AnnotatedObject::new(ROLE_CLASS, role.oid, "role", name, role.oid)?;
    object.incarnation = Some(role.object_id);
    Ok(object)
}

fn foreign_wrapper(context: &CatalogContext<'_>, name: &str) -> Result<AnnotatedObject, SQLError> {
    let catalog = context.catalog_read_view();
    let wrapper = catalog
        .snapshot()
        .definitions
        .foreign_wrappers
        .get(name)
        .ok_or_else(|| uqa_sql::schema::foreign_wrappers::missing_wrapper(name))?;
    let mut object = AnnotatedObject::new(
        uqa_sql::catalog::dependencies::FOREIGN_WRAPPER_CLASS,
        i64::from(wrapper.identity.oid),
        "foreign-data wrapper",
        name,
        wrapper.owner.oid,
    )?;
    object.incarnation = Some(wrapper.identity.object_id);
    Ok(object)
}

fn foreign_server(context: &CatalogContext<'_>, name: &str) -> Result<AnnotatedObject, SQLError> {
    let catalog = context.catalog_read_view();
    let server = catalog
        .snapshot()
        .definitions
        .foreign_servers
        .get(name)
        .ok_or_else(|| uqa_sql::schema::foreign_servers::missing_server(name))?;
    let mut object = AnnotatedObject::new(
        uqa_sql::catalog::dependencies::FOREIGN_SERVER_CLASS,
        i64::from(server.metadata.oid),
        "foreign server",
        name,
        server.metadata.owner.oid,
    )?;
    object.incarnation = Some(server.metadata.object_id);
    Ok(object)
}

fn configuration(
    context: &CatalogContext<'_>,
    name: &[String],
) -> Result<AnnotatedObject, SQLError> {
    let resources = context.session.catalog_row_resources()?;
    let control = resources.control();
    let kind = projection::NamespacedObject::Configuration;
    let oid = kind.require_oid(context, name, &control)?;
    let catalog = context.catalog_read_view();
    let config = catalog
        .snapshot()
        .definitions
        .text_search_definitions
        .configuration(oid)
        .ok_or_else(|| kind.missing(name, &control))?;
    AnnotatedObject::new(
        uqa_sql::catalog::dependencies::TEXT_SEARCH_CONFIG_CLASS,
        i64::from(oid),
        "text search configuration",
        config.name,
        config.owner.oid,
    )
}

fn index_support(
    context: &ObjectAnnotationContext<'_>,
    target: &uqa_sql::ast::IndexSupportTarget,
) -> Result<AnnotatedObject, SQLError> {
    let view = context.catalog.catalog_read_view();
    let (kind, row) = super::super::index_support::annotation(context.catalog, &view, target)?;
    let mut object = AnnotatedObject::new(
        target.kind.catalog_class(),
        i64::from(row.oid),
        kind,
        row.name,
        row.owner.oid,
    )?;
    if view
        .snapshot()
        .definitions
        .index_support
        .get(&row.oid)
        .is_some_and(|row| row.temporary)
    {
        object.persistence = uqa_sql::ast::RelationPersistence::Temporary;
    }
    Ok(object)
}

fn operator(
    context: &ObjectAnnotationContext<'_>,
    target: &uqa_sql::ast::OperatorTarget,
) -> Result<AnnotatedObject, SQLError> {
    use std::num::NonZeroU32;
    use uqa_sql::catalog::{dependencies::OPERATOR_CLASS, operators::declared::OperatorArguments};
    let input = |ty: &uqa_sql::ast::WrittenType| {
        let ty = type_object(context.catalog, &ty.type_name, false)?;
        NonZeroU32::new(ty.address.object_id)
            .ok_or_else(|| SQLError::Internal("missing operator argument type".into()))
    };
    let arguments = OperatorArguments {
        left: target.left.as_ref().map(input).transpose()?,
        right: target
            .right
            .as_ref()
            .map(input)
            .transpose()?
            .ok_or_else(|| super::super::operators::missing(target))?,
    };
    let view = context.catalog.catalog_read_view();
    let row = context
        .catalog
        .lookup_operator(&view, &target.name, arguments)?
        .ok_or_else(|| super::super::operators::missing(target))?;
    let mut object = AnnotatedObject::new(
        OPERATOR_CLASS,
        i64::from(row.oid),
        "operator",
        row.name,
        row.owner.oid,
    )?;
    if view
        .snapshot()
        .definitions
        .operators
        .get(&row.oid)
        .is_some_and(|row| row.temporary)
    {
        object.persistence = uqa_sql::ast::RelationPersistence::Temporary;
    }
    Ok(object)
}

fn cast(
    context: &ObjectAnnotationContext<'_>,
    target: &uqa_sql::ast::CastTarget,
) -> Result<AnnotatedObject, SQLError> {
    use uqa_sql::catalog::{casts::CastKey, dependencies::CAST_CLASS};
    let source = type_object(context.catalog, &target.source.type_name, false)?;
    let dest = type_object(context.catalog, &target.target.type_name, false)?;
    let catalog = context.catalog.catalog_read_view();
    let row = CastKey::new(source.address.object_id, dest.address.object_id)
        .and_then(|key| catalog.cast_row(key))
        .ok_or_else(|| crate::catalog::casts::missing(&source.name, &dest.name))?;
    let mut object = AnnotatedObject::new(
        CAST_CLASS,
        i64::from(row.oid),
        "cast",
        &format!("({} AS {})", source.name, dest.name),
        source.owner,
    )?;
    object.other_owner = Some(dest.owner);
    if [source.persistence, dest.persistence]
        .contains(&uqa_sql::ast::RelationPersistence::Temporary)
    {
        object.persistence = uqa_sql::ast::RelationPersistence::Temporary;
    }
    Ok(object)
}

fn transform(
    context: &ObjectAnnotationContext<'_>,
    target: &uqa_sql::ast::TransformTarget,
) -> Result<AnnotatedObject, SQLError> {
    use crate::catalog::transforms::{find_language, missing_language};
    use uqa_sql::catalog::{dependencies::TRANSFORM_CLASS, transforms::TransformKey};
    let ty = type_object(context.catalog, &target.data_type.type_name, false)?;
    let lang = find_language(&target.language).ok_or_else(|| missing_language(&target.language))?;
    let catalog = context.catalog.catalog_read_view();
    let row = TransformKey::new(ty.address.object_id, lang)
        .and_then(|key| catalog.snapshot().definitions.transforms.get(&key))
        .ok_or_else(|| {
            error(
                "42704",
                format!(
                    "transform for type {} language \"{}\" does not exist",
                    target.data_type.written, target.language
                ),
            )
        })?;
    AnnotatedObject::new(
        TRANSFORM_CLASS,
        i64::from(row.oid.get()),
        "type",
        &ty.name,
        ty.owner,
    )
}

pub(super) fn object(
    context: &ObjectAnnotationContext<'_>,
    target: &Target,
) -> Result<AnnotatedObject, SQLError> {
    match target {
        Target::Role(name) => role_target(context.catalog, name),
        Target::ForeignWrapper(name) => foreign_wrapper(context.catalog, name),
        Target::ForeignServer(name) => foreign_server(context.catalog, name),
        Target::TextSearchConfiguration(name) => configuration(context.catalog, name),
        Target::IndexSupport(target) => index_support(context, target),
        Target::Operator(target) => operator(context, target),
        Target::Cast(target) => cast(context, target),
        Target::Transform(target) => transform(context, target),
        Target::Language(name) => {
            use uqa_sql::catalog::languages::{language_name, language_oid};
            let oid = language_oid(name)
                .filter(|&oid| language_name(oid) == Some(name))
                .ok_or_else(|| missing("42704", "language", name))?;
            AnnotatedObject::new(
                LANGUAGE_CLASS,
                i64::from(oid),
                "language",
                name,
                uqa_core::catalog_role::RoleIdentity::BOOTSTRAP.oid,
            )
        }
        Target::Schema(name) => schema(context.catalog, name),
        Target::Statistics(name) if context.command == super::AnnotationCommand::Comment => {
            statistics(context.catalog, name)
        }
        Target::Collation(name)
            if matches!(
                context.command,
                super::AnnotationCommand::Comment | super::AnnotationCommand::Extension
            ) =>
        {
            collation(context.catalog, name)
        }
        Target::Database(name) => named(
            context.catalog,
            DATABASE_CLASS,
            "database",
            "pg_catalog.pg_database",
            "datname",
            "datdba",
            name,
        ),
        Target::Type(name) | Target::Domain(name) => {
            type_object(context.catalog, name, matches!(target, Target::Domain(_)))
        }
        Target::Function(written) => routine(context, written, RoutineAnnotation::Function),
        Target::Procedure(written) => routine(context, written, RoutineAnnotation::Procedure),
        Target::Routine(written) => routine(context, written, RoutineAnnotation::Routine),
        Target::Aggregate(written) => routine(context, written, RoutineAnnotation::Aggregate),
        Target::Tablespace(name) => named(
            context.catalog,
            TABLESPACE_CLASS,
            "tablespace",
            "pg_catalog.pg_tablespace",
            "spcname",
            "spcowner",
            name,
        ),
        Target::EventTrigger(name) => named(
            context.catalog,
            EVENT_TRIGGER_CLASS,
            "event trigger",
            "pg_catalog.pg_event_trigger",
            "evtname",
            "evtowner",
            name,
        ),
        Target::Extension(name) if context.command == super::AnnotationCommand::Comment => {
            extension(context, name)
        }
        Target::Publication(name) => {
            let catalog = context.catalog.catalog_read_view();
            let row = catalog.snapshot().definitions.publications.get(name);
            catalog_tuple(name, row, |row| row.owner.oid)
        }
        Target::Subscription(name) => {
            let catalog = context.catalog.catalog_read_view();
            let row = catalog.snapshot().definitions.subscriptions.get(name);
            catalog_tuple(name, row, |row| row.owner.oid)
        }
        Target::LargeObject(name) => large_object(context.catalog, name),
        _ => Err(error(
            "42809",
            "security labels are not supported for this type of object",
        )),
    }
}

fn catalog_tuple<R: super::super::named_tuples::NamedRow>(
    name: &str,
    object: Option<&R>,
    owner: impl FnOnce(&R) -> i64,
) -> Result<AnnotatedObject, SQLError> {
    let class = R::CLASS;
    let row = object.ok_or_else(|| missing("42704", class.label(), name))?;
    AnnotatedObject::new(
        class.class_id(),
        i64::from(row.oid().get()),
        class.label(),
        name,
        owner(row),
    )
}

fn missing(state: &str, kind: &str, name: &str) -> SQLError {
    error(state, format!("{kind} \"{name}\" does not exist"))
}

fn statistics(context: &CatalogContext<'_>, name: &[String]) -> Result<AnnotatedObject, SQLError> {
    use uqa_sql::catalog::named_definitions::StoredDefinition;
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let kind = projection::NamespacedObject::Statistics;
    let oid = kind.require_oid(context, name, &control)?;
    let catalog = context.catalog_read_view();
    let (identity, row) = catalog
        .snapshot()
        .definitions
        .statistics_objects
        .by_oid(oid)
        .ok_or_else(|| kind.missing(name, &control))?;
    let mut object = AnnotatedObject::new(
        uqa_sql::catalog::dependencies::STATISTIC_EXT_CLASS,
        i64::from(oid),
        "statistics object",
        &name.join("."),
        row.owner.oid,
    )?;
    if row.is_temporary(identity) {
        object.persistence = RelationPersistence::Temporary;
    }
    Ok(object)
}

fn collation(context: &CatalogContext<'_>, name: &[String]) -> Result<AnnotatedObject, SQLError> {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let kind = projection::NamespacedObject::Collation;
    let oid = kind.require_oid(context, name, &control)?;
    let catalog = context.catalog_read_view();
    let entry = catalog
        .snapshot()
        .definitions
        .collation_definitions
        .collation(oid)
        .ok_or_else(|| kind.missing(name, &control))?;
    let mut object = AnnotatedObject::new(
        uqa_sql::catalog::dependencies::COLLATION_CLASS,
        i64::from(oid),
        "collation",
        entry.name,
        entry.owner.oid,
    )?;
    if is_temporary_schema_name(entry.schema) {
        object.persistence = RelationPersistence::Temporary;
    }
    Ok(object)
}

fn schema(context: &CatalogContext<'_>, name: &str) -> Result<AnnotatedObject, SQLError> {
    let security = context
        .schema_security_for_privilege(name)
        .ok_or_else(|| missing("3F000", "schema", name))?;
    let mut object = AnnotatedObject::new(
        NAMESPACE_CLASS,
        security.namespace_oid(name),
        "schema",
        name,
        security.role_owner.oid,
    )?;
    if is_temporary_schema_name(name) {
        object.persistence = RelationPersistence::Temporary;
    }
    Ok(object)
}

fn large_object(context: &CatalogContext<'_>, name: &str) -> Result<AnnotatedObject, SQLError> {
    let oid = uqa_sql::catalog::security::large_objects::object_oid(name)?;
    let catalog = context.catalog_read_view();
    let object = catalog
        .snapshot()
        .definitions
        .large_objects
        .require_object(oid)?;
    AnnotatedObject::new(
        LARGE_OBJECT_CLASS,
        i64::from(oid),
        "large object",
        name,
        object.owner.oid,
    )
}

fn named(
    context: &CatalogContext<'_>,
    class: u32,
    kind: &'static str,
    catalog: &str,
    name_column: &str,
    owner_column: &str,
    name: &str,
) -> Result<AnnotatedObject, SQLError> {
    let row = object_rows(context, catalog, &["oid", name_column, owner_column])?
        .into_iter()
        .find(|row| text(row, name_column) == Some(name))
        .ok_or_else(|| {
            missing(
                if class == DATABASE_CLASS {
                    "3D000"
                } else {
                    "42704"
                },
                kind,
                name,
            )
        })?;
    AnnotatedObject::new(
        class,
        property(&row, "oid")?,
        kind,
        name,
        property(&row, owner_column)?,
    )
}

fn type_object(
    context: &CatalogContext<'_>,
    name: &str,
    domain: bool,
) -> Result<AnnotatedObject, SQLError> {
    let absent = || missing("42704", "type", name);
    let oid = projection::resolve_type_object_oid(context, name)?.ok_or_else(absent)?;
    let row = object_rows(
        context,
        "pg_catalog.pg_type",
        &["oid", "typname", "typtype", "typowner", "typnamespace"],
    )?
    .into_iter()
    .find(|row| integer(row, "oid") == Some(oid))
    .ok_or_else(absent)?;
    if domain && text(&row, "typtype") != Some("d") {
        return Err(error("42809", format!("\"{name}\" is not a domain")));
    }
    let mut object =
        AnnotatedObject::new(TYPE_CLASS, oid, "type", name, property(&row, "typowner")?)?;
    let namespace = property(&row, "typnamespace")?;
    if context
        .catalog_read_view()
        .snapshot()
        .temporary_namespace
        .as_ref()
        .is_some_and(|temp| {
            namespace == i64::from(temp.oids.namespace)
                || namespace == i64::from(temp.oids.toast_namespace)
        })
    {
        object.persistence = RelationPersistence::Temporary;
    }
    Ok(object)
}

#[derive(Clone, Copy)]
enum RoutineAnnotation {
    Function,
    Procedure,
    Routine,
    Aggregate,
}

impl RoutineAnnotation {
    fn lookup(self) -> AlterRoutineKind {
        match self {
            Self::Function | Self::Aggregate => AlterRoutineKind::Function,
            Self::Procedure => AlterRoutineKind::Procedure,
            Self::Routine => AlterRoutineKind::Routine,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Procedure => "procedure",
            Self::Routine => "routine",
            Self::Aggregate => "aggregate",
        }
    }
}

fn routine(
    context: &ObjectAnnotationContext<'_>,
    written: &WrittenRoutine,
    selection: RoutineAnnotation,
) -> Result<AnnotatedObject, SQLError> {
    let types = resolve_routine_identity_types(
        context.types,
        written.arg_types.as_deref(),
        &written.arg_type_references,
        context.command.sql(),
    )?;
    let catalog = context.catalog.catalog_read_view();
    let targets =
        RoutineTargets::collect(&catalog.snapshot().definitions.sql_user_functions, &catalog)?;
    let index = targets.named(
        &catalog,
        context.names,
        &written.name,
        types.as_deref(),
        selection.lookup(),
    )?;
    let identity = &targets.identities[index];
    if matches!(selection, RoutineAnnotation::Aggregate) && identity.kind != 'a' {
        let name = types.as_ref().map_or_else(
            || routine_name_display(&written.name),
            |types| routine_signature_display(context.names, &written.name, types),
        );
        return Err(error(
            "42809",
            format!("function {name} is not an aggregate"),
        ));
    }
    let mut object = AnnotatedObject::new(
        PROCEDURE_CLASS,
        i64::from(identity.oid),
        selection.description(),
        &routine_name_display(&written.name),
        uqa_core::catalog_role::RoleIdentity::BOOTSTRAP.oid,
    )?;
    if let RoutineTarget::User(routine) = &targets.targets[index] {
        object.owner = bound_routine_owner(&routine.def)?.oid;
        object.incarnation = routine.def.object_id;
        if is_temporary_schema_name(&identity.relation.schema) {
            object.persistence = RelationPersistence::Temporary;
        }
    }
    Ok(object)
}
