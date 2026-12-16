//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower `PostgreSQL` extension parse nodes once, before catalog selection.

use super::{
    extract_string, extract_strings,
    relations::option_element,
    tree::{definition_option, set_definition_option as set},
    Result, SQLError,
};
use crate::ast::ExtensionStmt;
use pg_query::protobuf::{
    AlterExtensionContentsStmt, AlterExtensionStmt, AlterObjectSchemaStmt, CreateExtensionStmt,
    DropBehavior, DropStmt, Node,
};

#[derive(Default)]
struct Options {
    schema: Option<String>,
    version: Option<String>,
    cascade: Option<bool>,
}

fn options(nodes: &[Node]) -> Result<Options> {
    let mut parsed = Options::default();
    for node in nodes {
        let option = definition_option(option_element(node)?)?;
        match option.name.as_str() {
            "schema" => set(&mut parsed.schema, || {
                option.text().map(std::borrow::Cow::into_owned)
            })?,
            "new_version" => set(&mut parsed.version, || {
                option.text().map(std::borrow::Cow::into_owned)
            })?,
            "cascade" => set(&mut parsed.cascade, || option.boolean())?,
            other => {
                return Err(SQLError::Internal(format!(
                    "unknown extension option {other}"
                )))
            }
        }
    }
    Ok(parsed)
}

pub(super) fn create(stmt: &CreateExtensionStmt) -> Result<ExtensionStmt> {
    let opts = options(&stmt.options)?;
    Ok(ExtensionStmt::Create {
        name: stmt.extname.clone(),
        if_not_exists: stmt.if_not_exists,
        schema: opts.schema,
        version: opts.version,
        cascade: opts.cascade.unwrap_or(false),
    })
}

pub(super) fn update(stmt: &AlterExtensionStmt) -> Result<ExtensionStmt> {
    Ok(ExtensionStmt::Update {
        name: stmt.extname.clone(),
        version: options(&stmt.options)?.version,
    })
}

pub(super) fn move_schema(stmt: &AlterObjectSchemaStmt) -> Result<ExtensionStmt> {
    let name = stmt
        .object
        .as_deref()
        .ok_or_else(|| SQLError::Internal("missing extension name".into()))?;
    Ok(ExtensionStmt::SetSchema {
        name: extract_string(name)?,
        schema: stmt.newschema.clone(),
    })
}

pub(super) fn member(stmt: &AlterExtensionContentsStmt) -> Result<ExtensionStmt> {
    use pg_query::protobuf::ObjectType;
    if matches!(
        stmt.objtype(),
        ObjectType::ObjectDatabase
            | ObjectType::ObjectExtension
            | ObjectType::ObjectIndex
            | ObjectType::ObjectPublication
            | ObjectType::ObjectRole
            | ObjectType::ObjectStatisticExt
            | ObjectType::ObjectSubscription
            | ObjectType::ObjectTablespace
    ) {
        return Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: "cannot add an object of this type to an extension".into(),
        });
    }
    let add = match stmt.action {
        1 => true,
        -1 => false,
        _ => {
            return Err(SQLError::Internal(
                "invalid extension membership action".into(),
            ))
        }
    };
    use crate::ast::CatalogObjectTarget as Target;
    let object = stmt
        .object
        .as_deref()
        .ok_or_else(|| SQLError::Internal("missing extension member".into()))?;
    let target = match stmt.objtype() {
        ObjectType::ObjectFdw => Target::ForeignWrapper(extract_string(object)?),
        ObjectType::ObjectForeignServer => Target::ForeignServer(extract_string(object)?),
        ObjectType::ObjectTransform => {
            Target::Transform(super::transforms::transform_target(object)?)
        }
        ObjectType::ObjectTsconfiguration => {
            let Some(super::NodeEnum::List(list)) = object.node.as_ref() else {
                return Err(SQLError::Internal(
                    "missing text search configuration".into(),
                ));
            };
            Target::TextSearchConfiguration(extract_strings(&list.items)?)
        }
        kind => super::security_labels::parse_target(kind, Some(object), "ALTER EXTENSION")?,
    };
    Ok(ExtensionStmt::Member {
        name: stmt.extname.clone(),
        add,
        target,
    })
}

pub(super) fn drop_objects(stmt: &DropStmt) -> Result<ExtensionStmt> {
    Ok(ExtensionStmt::Drop {
        names: extract_strings(&stmt.objects)?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ast::CatalogObjectTarget, Statement};

    #[test]
    fn preserve_quoted_names_opaque_versions_and_operations() {
        let statements = crate::compile(
            r#"CREATE EXTENSION IF NOT EXISTS "Pack.test" WITH SCHEMA "Pkg" VERSION 'vA' CASCADE;
               ALTER EXTENSION "Pack.test" UPDATE TO 'next';
               ALTER EXTENSION "Pack.test" SET SCHEMA public;
               ALTER EXTENSION "Pack.test" ADD TABLE public.readings;
               ALTER EXTENSION "Pack.test" DROP TABLE public.readings;
               DROP EXTENSION IF EXISTS "Pack.test", other CASCADE;"#,
        )
        .unwrap();
        let items: Vec<_> = statements
            .into_iter()
            .map(|statement| {
                let Statement::Extension(command) = statement else {
                    panic!("extension statement")
                };
                command
            })
            .collect();
        assert!(
            matches!(&items[0], ExtensionStmt::Create { name, if_not_exists:true, schema:Some(ns), version:Some(v), cascade:true } if name == "Pack.test" && ns == "Pkg" && v == "vA")
        );
        assert!(matches!(&items[1], ExtensionStmt::Update { version:Some(v), .. } if v == "next"));
        assert!(matches!(&items[2], ExtensionStmt::SetSchema { schema, .. } if schema == "public"));
        for (item, expected) in items[3..5].iter().zip([true, false]) {
            assert!(
                matches!(item, ExtensionStmt::Member { add, target:CatalogObjectTarget::Table(name), .. } if *add == expected && name == "public.readings")
            );
        }
        assert!(
            matches!(&items[5], ExtensionStmt::Drop { names, if_exists:true, cascade:true } if names == &["Pack.test","other"])
        );
        assert_eq!(
            crate::compile("CREATE EXTENSION foo VERSION 'a' VERSION 'b'")
                .unwrap_err()
                .sqlstate(),
            Some("42601")
        );
    }
}
