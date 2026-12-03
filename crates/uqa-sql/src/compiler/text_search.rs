//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower configuration and mapping syntax without resolving any catalog reference.

use super::{extract_string, NodeEnum, Result, SQLError};
use crate::ast::{
    TextSearchConfigurationOption, TextSearchConfigurationStmt, TextSearchMappingChange,
};
use pg_query::protobuf::{
    AlterTsConfigType, AlterTsConfigurationStmt, DefineStmt, DropBehavior, DropStmt, Node,
};

fn components(nodes: &[Node]) -> Result<Vec<String>> {
    nodes.iter().map(extract_string).collect()
}

fn object(node: &Node) -> Result<Vec<String>> {
    match node.node.as_ref() {
        Some(NodeEnum::List(list)) => components(&list.items),
        _ => Err(SQLError::Internal("text search object has no name".into())),
    }
}

pub(super) fn create(stmt: &DefineStmt) -> Result<TextSearchConfigurationStmt> {
    let options = stmt
        .definition
        .iter()
        .map(|node| {
            let Some(NodeEnum::DefElem(option)) = node.node.as_ref() else {
                return Err(SQLError::Internal(
                    "invalid text search configuration option".into(),
                ));
            };
            let value = match option.arg.as_deref().and_then(|n| n.node.as_ref()) {
                Some(NodeEnum::TypeName(name)) => Some(components(&name.names)?),
                Some(NodeEnum::String(name)) => Some(vec![name.sval.clone()]),
                Some(NodeEnum::List(list)) => Some(components(&list.items)?),
                _ => None,
            };
            Ok(TextSearchConfigurationOption {
                name: option.defname.clone(),
                value,
            })
        })
        .collect::<Result<_>>()?;
    Ok(TextSearchConfigurationStmt::Create {
        name: components(&stmt.defnames)?,
        options,
    })
}

pub(super) fn mapping(stmt: &AlterTsConfigurationStmt) -> Result<TextSearchConfigurationStmt> {
    use AlterTsConfigType as Kind;
    let dictionaries = stmt.dicts.iter().map(object).collect::<Result<Vec<_>>>()?;
    let change = match stmt.kind() {
        Kind::AlterTsconfigAddMapping => TextSearchMappingChange::Add(dictionaries),
        Kind::AlterTsconfigAlterMappingForToken => TextSearchMappingChange::Set(dictionaries),
        Kind::AlterTsconfigReplaceDict | Kind::AlterTsconfigReplaceDictForToken => {
            let [old, new] = dictionaries.try_into().map_err(|_| {
                SQLError::Internal("dictionary replacement requires two names".into())
            })?;
            TextSearchMappingChange::Replace { old, new }
        }
        Kind::AlterTsconfigDropMapping => TextSearchMappingChange::Drop {
            if_exists: stmt.missing_ok,
        },
        Kind::AlterTsconfigTypeUndefined => {
            return Err(SQLError::Internal(
                "invalid text search mapping operation".into(),
            ))
        }
    };
    Ok(TextSearchConfigurationStmt::Map {
        name: components(&stmt.cfgname)?,
        tokens: components(&stmt.tokentype)?,
        change,
    })
}

pub(super) fn drop_configurations(stmt: &DropStmt) -> Result<TextSearchConfigurationStmt> {
    Ok(TextSearchConfigurationStmt::Drop {
        names: stmt.objects.iter().map(object).collect::<Result<_>>()?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}
