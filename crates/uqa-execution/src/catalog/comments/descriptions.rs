//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve local and cluster-wide descriptions by their original catalog address.

use super::CommentAddress;
use crate::catalog::{context::CatalogContext, CatalogReadView};
use uqa_core::{memory::ProductionControl, RelationIdentity, Value};
use uqa_sql::{
    catalog::{
        databases::BOOTSTRAP_DATABASES, dependencies::DATABASE_CLASS,
        security::table::selection::SelectPrivileges, SystemRelation, VirtualRelation,
    },
    ResultRow, SQLError,
};

impl CommentAddress {
    pub(super) fn relation(self) -> uqa_sql::catalog::VirtualRelation {
        if self.shared() {
            uqa_sql::catalog::VirtualRelation::PgShDescription
        } else {
            uqa_sql::catalog::VirtualRelation::PgDescription
        }
    }

    pub(super) fn bootstrap_description(self) -> Option<&'static str> {
        if self.class_id == uqa_sql::catalog::dependencies::EXTENSION_CLASS {
            return uqa_sql::catalog::extensions::ExtensionRegistry::bootstrap_descriptions()
                .find(|(object, _)| Self::from(*object) == self)
                .map(|(_, text)| text);
        }
        if self.class_id != DATABASE_CLASS || self.sub_id != 0 {
            return None;
        }
        BOOTSTRAP_DATABASES
            .iter()
            .find(|database| database.oid == self.object_id)
            .map(|database| database.description)
    }

    pub(super) fn effective_description(self, stored: Option<&String>) -> Option<&str> {
        stored
            .map(String::as_str)
            .or_else(|| self.bootstrap_description())
            .filter(|description| !description.is_empty())
    }

    /// An empty override records deletion of a description supplied by the bootstrap catalog.
    pub(super) fn valid_text_length(self, length: usize) -> bool {
        length > 0 || self.bootstrap_description().is_some()
    }
}

fn row(object: CommentAddress, text: &str) -> ResultRow {
    let mut result = ResultRow::from([
        ("objoid".into(), Value::Int(i64::from(object.object_id))),
        ("classoid".into(), Value::Int(i64::from(object.class_id))),
        ("description".into(), Value::Str(text.into())),
    ]);
    if !object.shared() {
        result.insert("objsubid".into(), Value::Int(i64::from(object.sub_id)));
    }
    result
}

pub fn rows(catalog: &CatalogReadView) -> Vec<ResultRow> {
    let comments = &catalog.snapshot().definitions.comments;
    let overrides = comments
        .iter()
        .filter(|(address, text)| !address.shared() && !text.is_empty())
        .map(|(address, text)| row(*address, text));
    let bootstrap = uqa_sql::catalog::extensions::ExtensionRegistry::bootstrap_descriptions()
        .filter_map(|(object, text)| {
            let address = CommentAddress::from(object);
            comments.get(&address).is_none().then(|| row(address, text))
        });
    overrides.chain(bootstrap).collect()
}

pub fn shared_rows(catalog: &CatalogReadView) -> Vec<ResultRow> {
    let snapshot = catalog.snapshot();
    let comments = &snapshot.definitions.comments;
    let overrides = comments
        .iter()
        .filter(|(address, text)| address.shared() && !text.is_empty())
        .map(|(address, text)| row(*address, text));
    let bootstrap = BOOTSTRAP_DATABASES.iter().filter_map(|database| {
        let address = CommentAddress {
            object_id: database.oid,
            class_id: DATABASE_CLASS,
            sub_id: 0,
        };
        comments
            .get(&address)
            .is_none()
            .then(|| row(address, database.description))
    });
    overrides.chain(bootstrap).collect()
}

pub fn object_description(
    catalog: &CatalogReadView,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    lookup(catalog, arguments, false)
}

/// The SQL wrappers read their catalog columns with the invoking role, including the catalog-name subquery in the two-argument forms.
pub(crate) fn read_description(
    context: &CatalogContext<'_>,
    arguments: &[Value],
    shared: bool,
    control: &ProductionControl<'_>,
) -> Result<Value, SQLError> {
    if arguments.contains(&Value::Null) {
        return Ok(Value::Null);
    }
    let catalog = context.catalog_read_view();
    let definitions = &catalog.snapshot().definitions;
    let role = context.current_role();
    let privileges = SelectPrivileges {
        subject: &role,
        roles: &definitions.roles,
        memberships: definitions,
        control: *control,
    };
    let read = |relation: VirtualRelation, columns: &[&str]| {
        let identity = RelationIdentity::new(relation.namespace(), relation.name());
        let security = definitions.system_relation_security.get(&identity);
        let system = SystemRelation::Projected(relation);
        if !privileges.system(system, security, None)? {
            for column in columns {
                if !privileges.system(system, security, Some(column))? {
                    return Err(SQLError::Routine {
                        sqlstate: "42501".into(),
                        message: format!("permission denied for table {}", relation.name()),
                    });
                }
            }
        }
        Ok(())
    };
    let check = || {
        if shared {
            read(
                VirtualRelation::PgShDescription,
                &["objoid", "classoid", "description"],
            )?;
        } else if arguments.len() == 2 {
            read(
                VirtualRelation::PgDescription,
                &["objoid", "classoid", "objsubid", "description"],
            )?;
        } else {
            read(
                VirtualRelation::PgDescription,
                &["objoid", "objsubid", "description"],
            )?;
        }
        if arguments.len() == 2 {
            read(
                VirtualRelation::PgClass,
                &["oid", "relname", "relnamespace"],
            )?;
        }
        Ok(())
    };
    check().map_err(|error: SQLError| {
        let name = if shared {
            "shobj_description"
        } else {
            "obj_description"
        };
        error.with_context(format!("SQL function \"{name}\" statement 1"))
    })?;
    lookup(&catalog, arguments, shared)
}

fn lookup(catalog: &CatalogReadView, arguments: &[Value], shared: bool) -> Result<Value, SQLError> {
    if arguments.contains(&Value::Null) {
        return Ok(Value::Null);
    }
    let (oid, class) = match arguments {
        [Value::Int(oid)] if !shared => (*oid, None),
        [Value::Int(oid), Value::Str(class)] => {
            let Some(class) = SystemRelation::at("pg_catalog", class) else {
                return Ok(Value::Null);
            };
            (*oid, Some(class.oid()))
        }
        _ => {
            return Err(SQLError::TypeMismatch(if shared {
                "shobj_description requires an oid and a catalog name".into()
            } else {
                "obj_description requires an oid and an optional catalog name".into()
            }))
        }
    };
    let Ok(object_id) = u32::try_from(oid) else {
        return Ok(Value::Null);
    };
    let first = CommentAddress {
        object_id,
        sub_id: 0,
        class_id: 0,
    };
    let snapshot = catalog.snapshot();
    let comments = &snapshot.definitions.comments;
    let text = if let Some(class) = class {
        let Ok(class_id) = u32::try_from(class) else {
            return Ok(Value::Null);
        };
        let address = CommentAddress { class_id, ..first };
        if address.shared() != shared {
            return Ok(Value::Null);
        }
        address.effective_description(comments.get(&address))
    } else {
        let last = CommentAddress {
            class_id: u32::MAX,
            ..first
        };
        comments
            .range(first..=last)
            .find(|(address, _)| !address.shared())
            .map(|(_, value)| value.as_str())
            .or_else(|| {
                uqa_sql::catalog::extensions::ExtensionRegistry::bootstrap_descriptions()
                    .find(|(address, _)| address.object_id == object_id)
                    .map(|(_, text)| text)
            })
            .filter(|value| !value.is_empty())
    };
    Ok(text.map_or(Value::Null, |value| Value::Str(value.into())))
}
