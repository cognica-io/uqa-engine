//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `getObjectDescription`: an object named by its catalog, OID and column number, as `DROP` diagnostics and `pg_describe_object` name it. Relations, types and routines are named as their `reg*` output names them, qualified when the search path does not find them.

use super::super::regtypes::collation_name_for_address;
use super::objects::{CatalogObjects, ConstraintOwner, MemberObject};
use crate::catalog::context::CatalogContext;
use uqa_sql::ast::ColumnType;
use uqa_sql::catalog::dependencies::{
    ObjectAddress, ATTRIBUTE_DEFAULT_CLASS, COLLATION_CLASS, CONSTRAINT_CLASS, DATABASE_CLASS,
    DEFAULT_ACL_CLASS, EXTENSION_CLASS, FOREIGN_SERVER_CLASS, FOREIGN_WRAPPER_CLASS,
    LANGUAGE_CLASS, NAMESPACE_CLASS, POLICY_CLASS, PROCEDURE_CLASS, PUBLICATION_CLASS,
    PUBLICATION_NAMESPACE_CLASS, PUBLICATION_RELATION_CLASS, RELATION_CLASS, REWRITE_CLASS,
    ROLE_CLASS, ROLE_MEMBERSHIP_CLASS, STATISTIC_EXT_CLASS, TRIGGER_CLASS, TYPE_CLASS,
    USER_MAPPING_CLASS,
};
use uqa_sql::catalog::languages::language_name;
use uqa_sql::SQLError;

/// Recognized catalog classes without a member in this catalog snapshot.
fn has_no_members(class: u32) -> bool {
    use uqa_sql::catalog::{dependencies::TABLESPACE_CLASS, VirtualRelation};
    class == TABLESPACE_CLASS
        || [VirtualRelation::PgAm, VirtualRelation::PgConversion]
            .iter()
            .any(|relation| relation.oid() == i64::from(class))
}

fn subscription_description(context: &CatalogContext<'_>, oid: u32) -> Option<String> {
    context
        .catalog_read_view()
        .snapshot()
        .definitions
        .subscriptions
        .by_oid(oid)
        .map(|(name, _)| format!("subscription {name}"))
}

pub(super) fn describe(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    Ok(match object.class_id {
        uqa_sql::catalog::dependencies::SUBSCRIPTION_CLASS => {
            subscription_description(context, object.object_id)
        }
        RELATION_CLASS => return relation_or_column(context, objects, object),
        PROCEDURE_CLASS => reg_output(context, &ColumnType::Regprocedure, object.object_id)?
            .map(|name| format!("function {name}")),
        TYPE_CLASS => {
            type_name(context, objects, object.object_id)?.map(|name| format!("type {name}"))
        }
        STATISTIC_EXT_CLASS => statistics_description(context, objects, object.object_id)?,
        COLLATION_CLASS => {
            collation_name_for_address(context, &objects.collations, object.object_id)?
                .map(|name| format!("collation {name}"))
        }
        NAMESPACE_CLASS => objects
            .namespace_name(object.object_id)
            .map(|name| format!("schema {name}")),
        uqa_sql::catalog::dependencies::LARGE_OBJECT_CLASS => objects
            .is_unpinned(object)
            .then(|| format!("large object {}", object.object_id)),
        uqa_sql::catalog::dependencies::PARAMETER_ACL_CLASS => objects
            .parameter_names
            .get(&object.object_id)
            .map(|name| format!("parameter {name}")),
        USER_MAPPING_CLASS => user_mapping_description(objects, object.object_id)?,
        FOREIGN_SERVER_CLASS => objects
            .foreign_server_name(object.object_id)
            .map(|name| format!("server {name}")),
        FOREIGN_WRAPPER_CLASS => objects
            .foreign_wrapper_object(object.object_id)
            .map(|(name, _)| format!("foreign-data wrapper {name}")),
        ROLE_CLASS => objects
            .role_name(object.object_id)
            .map(|name| format!("role {name}")),
        DATABASE_CLASS => (i64::from(object.object_id) == uqa_sql::catalog::DATABASE_OID)
            .then(|| format!("database {}", uqa_sql::catalog::DATABASE_NAME)),
        LANGUAGE_CLASS => language_name(object.object_id).map(|name| format!("language {name}")),
        uqa_sql::catalog::dependencies::MODEL_INSTANCE_CLASS => objects
            .model_instances
            .get(&object.object_id)
            .map(|name| format!("data model instance {}", name.qualified_name())),
        EXTENSION_CLASS => objects
            .extensions
            .get(&object.object_id)
            .map(|name| format!("extension {name}")),
        uqa_sql::catalog::dependencies::TEXT_SEARCH_CONFIG_CLASS
        | uqa_sql::catalog::dependencies::TEXT_SEARCH_DICTIONARY_CLASS
        | uqa_sql::catalog::dependencies::TEXT_SEARCH_PARSER_CLASS
        | uqa_sql::catalog::dependencies::TEXT_SEARCH_TEMPLATE_CLASS => {
            super::text_search::describe(context, objects, object)?
        }
        uqa_sql::catalog::dependencies::TRANSFORM_CLASS => {
            transform_description(context, objects, object)?
        }
        class if uqa_sql::catalog::index::operator_families::declared::is_support_class(class) => {
            support_description(context, objects, object)?
        }
        uqa_sql::catalog::dependencies::OPERATOR_CLASS => {
            operator_description(context, objects, object)?
        }
        uqa_sql::catalog::dependencies::CAST_CLASS => cast_description(context, objects, object)?,
        CONSTRAINT_CLASS
        | ATTRIBUTE_DEFAULT_CLASS
        | POLICY_CLASS
        | REWRITE_CLASS
        | TRIGGER_CLASS
        | PUBLICATION_CLASS
        | PUBLICATION_NAMESPACE_CLASS
        | PUBLICATION_RELATION_CLASS
        | uqa_sql::catalog::dependencies::EVENT_TRIGGER_CLASS
        | ROLE_MEMBERSHIP_CLASS => {
            member_description(context, objects, object.class_id, object.object_id)?
        }
        DEFAULT_ACL_CLASS => {
            let Some(key) = objects.default_acls.get(&object.object_id) else {
                return Ok(None);
            };
            let owner = u32::try_from(key.owner.oid)
                .map_err(|_| SQLError::Internal("invalid default privilege owner".into()))?;
            let role = objects
                .role_name(owner)
                .ok_or_else(|| SQLError::Internal("missing default privilege owner".into()))?;
            let namespace = objects
                .namespace_name(key.namespace)
                .map_or_else(String::new, |name| format!(" in schema {name}"));
            let kind = key.object.noun();
            Some(format!(
                "default privileges on new {kind}s belonging to role {role}{namespace}"
            ))
        }
        class if has_no_members(class) => None,
        class => {
            return Err(SQLError::Routine {
                sqlstate: "XX000".into(),
                message: format!("unsupported object class: {class}"),
            })
        }
    })
}

fn statistics_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    let Some(name) = objects.statistics.get(&oid) else {
        return Ok(None);
    };
    let visible = super::super::pg_catalog::extended_statistics::visible(
        context,
        name,
        oid,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    let display = if visible {
        uqa_sql::expr::quote_ident(&name.name)
    } else {
        name.qualified_name()
    };
    Ok(Some(format!("statistics object {display}")))
}

fn transform_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    let Some(key) = objects.transforms.get(&object.object_id) else {
        return Ok(None);
    };
    Ok(type_name(context, objects, key.type_oid.get())?
        .zip(language_name(key.language_oid.get()))
        .map(|(ty, language)| format!("transform for {ty} language {language}")))
}

fn operator_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    let view = context.catalog_read_view();
    let Some(row) = view.operator_by_oid(object.object_id) else {
        return Ok(None);
    };
    let Some(namespace) = u32::try_from(row.namespace)
        .ok()
        .and_then(|oid| objects.namespace_name(oid))
    else {
        return Ok(None);
    };
    let name = context.display_operator(&view, row, namespace)?;
    let signature = super::identity::operator_signature(&name, row, |oid| {
        Ok(type_name(context, objects, oid)?.unwrap_or_else(|| oid.to_string()))
    })?;
    Ok(Some(format!("operator {}", signature.0)))
}

fn cast_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    let types = match objects.member(object.class_id, object.object_id) {
        Some(MemberObject::Cast(key)) => Some((key.source.get(), key.target.get())),
        Some(MemberObject::RangeCast { source, target }) => Some((*source, *target)),
        _ => uqa_sql::type_resolution::builtin_casts()
            .find(|cast| cast.oid == object.object_id)
            .map(|cast| (cast.source, cast.target)),
    };
    let Some((source, target)) = types else {
        return Ok(None);
    };
    Ok(type_name(context, objects, source)?
        .zip(type_name(context, objects, target)?)
        .map(|(source, target)| format!("cast from {source} to {target}")))
}

fn user_mapping_description(
    objects: &CatalogObjects,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    let Some((key, _)) = objects.user_mappings.get(&oid) else {
        return Ok(None);
    };
    let server = objects
        .foreign_server_name(key.server.oid)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "XX000".into(),
            message: format!("cache lookup failed for foreign server {}", key.server.oid),
        })?;
    let role = match key.role {
        None => "public",
        Some(role) => u32::try_from(role.oid)
            .ok()
            .and_then(|oid| objects.role_name(oid))
            .ok_or_else(|| SQLError::Routine {
                sqlstate: "42704".into(),
                message: format!("invalid role OID: {}", role.oid),
            })?,
    };
    Ok(Some(format!("user mapping for {role} on server {server}")))
}

fn member_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    class_id: u32,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    let Some(member) = objects.member(class_id, oid) else {
        return Ok(None);
    };
    let relation = |oid| relation_description(context, objects, oid);
    Ok(match member {
        MemberObject::Constraint {
            name,
            owner: ConstraintOwner::Domain(_),
            ..
        } => Some(format!("constraint {name}")),
        MemberObject::Constraint {
            name,
            owner: ConstraintOwner::Relation(oid),
            ..
        } => relation(*oid)?.map(|relation| format!("constraint {name} on {relation}")),
        MemberObject::AttributeDefault {
            relation: oid,
            column,
        } => {
            let Some(relation) = relation(*oid)? else {
                return Ok(None);
            };
            column_name(objects, *oid, *column)
                .map(|name| format!("default value for column {name} of {relation}"))
        }
        MemberObject::Rule {
            name,
            relation: oid,
        } => relation(*oid)?.map(|relation| format!("rule {name} on {relation}")),
        MemberObject::Trigger {
            name,
            relation: oid,
        } => relation(*oid)?.map(|relation| format!("trigger {name} on {relation}")),
        MemberObject::Policy {
            name,
            relation: oid,
        } => relation(*oid)?.map(|relation| format!("policy {name} on {relation}")),
        MemberObject::Publication(name) => Some(format!("publication {name}")),
        MemberObject::PublicationMember {
            publication,
            target,
        } => {
            let Some(MemberObject::Publication(name)) =
                objects.member(PUBLICATION_CLASS, *publication)
            else {
                return Ok(None);
            };
            let subject = match target.class_id {
                RELATION_CLASS => relation(target.object_id)?,
                NAMESPACE_CLASS => objects
                    .namespace_name(target.object_id)
                    .map(|schema| format!("schema {schema}")),
                _ => None,
            };
            subject.map(|s| format!("publication of {s} in publication {name}"))
        }
        MemberObject::EventTrigger(name) => Some(format!("event trigger {name}")),
        MemberObject::IndexSupport
        | MemberObject::Operator
        | MemberObject::Cast(_)
        | MemberObject::RangeCast { .. } => None,
        MemberObject::Membership { member, role } => objects
            .role_name(*member)
            .zip(objects.role_name(*role))
            .map(|(member, role)| format!("membership of role {member} in role {role}")),
    })
}

/// `getRelationDescription`: the relation's kind and name, qualified when the search path does not find it.
fn relation_or_column(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    let Some(relation) = relation_description(context, objects, object.object_id)? else {
        return Ok(None);
    };
    Ok(if object.sub_id == 0 {
        Some(relation)
    } else {
        column_name(objects, object.object_id, object.sub_id)
            .map(|name| format!("column {name} of {relation}"))
    })
}

fn relation_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    let kind = match objects.relation(oid) {
        Some(relation) => relation.kind,
        None => {
            let Some(relation) = system_relation(oid) else {
                return Ok(None);
            };
            relation.relation_kind()
        }
    };
    Ok(reg_output(context, &ColumnType::Regclass, oid)?
        .map(|name| format!("{} {name}", kind.description())))
}

/// The name of a relation's attribute; `None` for a column number the relation does not have.
pub(super) fn column_name(objects: &CatalogObjects, relation: u32, column: i32) -> Option<String> {
    if column < 0 {
        let kind = objects
            .relation(relation)
            .map(|relation| relation.kind)
            .or_else(|| {
                system_relation(relation).map(uqa_sql::catalog::SystemRelation::relation_kind)
            })?;
        return uqa_sql::schema::columns::system_attribute_name(i64::from(column))
            .filter(|_| kind.has_system_columns())
            .map(str::to_owned);
    }
    let index = usize::try_from(column).ok()?.checked_sub(1)?;
    match objects.relation(relation) {
        Some(relation) => relation
            .columns
            .iter()
            .enumerate()
            .find(|(index, candidate)| {
                uqa_sql::catalog::relation_attributes::column_number(candidate, *index)
                    .is_ok_and(|number| i32::from(number) == column)
            })
            .map(|(_, column)| column.name.clone())
            .or_else(|| {
                relation
                    .dropped_columns
                    .iter()
                    .find(|(number, _)| i32::from(*number) == column)
                    .map(|(_, name)| name.clone())
            }),
        None => system_relation(relation)?
            .column_names()
            .into_iter()
            .nth(index),
    }
}

pub(super) fn system_relation(oid: u32) -> Option<uqa_sql::catalog::SystemRelation> {
    uqa_sql::catalog::SystemRelation::all().find(|relation| relation.oid() == i64::from(oid))
}

/// `format_type_be`: a relation's row type prints as its relation, and the row type's array type with brackets.
pub(super) fn type_name(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    let format = |oid: u32| {
        super::super::format_type_object(context, i64::from(oid)).map_err(SQLError::Internal)
    };
    if let Some(name) = format(oid)? {
        return Ok(Some(name));
    }
    match objects.row_type_of_array(oid) {
        Some(row_type) => Ok(format(row_type)?.map(|name| format!("{name}[]"))),
        None => Ok(None),
    }
}

fn reg_output(
    context: &CatalogContext<'_>,
    ty: &ColumnType,
    oid: u32,
) -> Result<Option<String>, SQLError> {
    super::super::resolve_regtype_output(context, ty, i64::from(oid)).map_err(SQLError::Internal)
}

fn support_description(
    context: &CatalogContext<'_>,
    objects: &CatalogObjects,
    object: ObjectAddress,
) -> Result<Option<String>, SQLError> {
    use crate::catalog::index_support::description;
    use uqa_sql::{
        ast::{IndexMemberKind, IndexSupportKind},
        catalog::dependencies::{OPCLASS_CLASS, OPFAMILY_CLASS},
    };
    let view = context.catalog_read_view();
    let registry = &view.snapshot().definitions.index_support;
    let id = object.object_id;
    let (label, ty, referent, family, number, left, right) = match object.class_id {
        OPCLASS_CLASS => return description(context, &view, IndexSupportKind::Class, id),
        OPFAMILY_CLASS => return description(context, &view, IndexSupportKind::Family, id),
        c if c == IndexMemberKind::Operator.catalog_class() => {
            let Some(op) = registry.family_operators().find(|op| op.oid == id) else {
                return Ok(None);
            };
            (
                "operator",
                ColumnType::Regoperator,
                op.operator,
                op.family,
                op.strategy,
                op.left_type,
                op.right_type,
            )
        }
        _ => {
            let Some(proc) = registry.support_procedures().find(|p| p.oid == id) else {
                return Ok(None);
            };
            (
                "function",
                ColumnType::Regprocedure,
                proc.function,
                proc.family,
                proc.number,
                proc.left_type,
                proc.right_type,
            )
        }
    };
    let Some(family) = description(context, &view, IndexSupportKind::Family, family)? else {
        return Ok(None);
    };
    let operand = |ty: u32| {
        type_name(context, objects, ty).map(|name| name.unwrap_or_else(|| ty.to_string()))
    };
    let usage = reg_output(context, &ty, referent)?.unwrap_or_else(|| referent.to_string());
    Ok(Some(format!(
        "{label} {number} ({}, {}) of {family}: {usage}",
        operand(left)?,
        operand(right)?
    )))
}
