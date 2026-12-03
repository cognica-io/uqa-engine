//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lower configuration and mapping syntax without resolving any catalog reference.

use super::{extract_strings, NodeEnum, Result, SQLError};
use crate::ast::{TextSearchMappingChange, TextSearchObjectKind, TextSearchOption, TextSearchStmt};
use pg_query::protobuf::{
    AlterTsConfigType, AlterTsConfigurationStmt, DefineStmt, DropBehavior, DropStmt, Node,
};

fn object(node: &Node) -> Result<Vec<String>> {
    match node.node.as_ref() {
        Some(NodeEnum::List(list)) => extract_strings(&list.items),
        _ => Err(SQLError::Internal("text search object has no name".into())),
    }
}

pub(super) fn create(stmt: &DefineStmt) -> Result<TextSearchStmt> {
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
                Some(NodeEnum::TypeName(name)) => Some(extract_strings(&name.names)?),
                Some(NodeEnum::String(name)) => Some(vec![name.sval.clone()]),
                Some(NodeEnum::List(list)) => Some(extract_strings(&list.items)?),
                _ => None,
            };
            Ok(TextSearchOption {
                name: option.defname.clone(),
                value,
            })
        })
        .collect::<Result<_>>()?;
    Ok(TextSearchStmt::Create {
        name: extract_strings(&stmt.defnames)?,
        options,
    })
}

pub(super) fn mapping(stmt: &AlterTsConfigurationStmt) -> Result<TextSearchStmt> {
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
    Ok(TextSearchStmt::Map {
        name: extract_strings(&stmt.cfgname)?,
        tokens: extract_strings(&stmt.tokentype)?,
        change,
    })
}

pub(super) fn drop_objects(kind: TextSearchObjectKind, stmt: &DropStmt) -> Result<TextSearchStmt> {
    Ok(TextSearchStmt::Drop {
        kind,
        names: stmt.objects.iter().map(object).collect::<Result<_>>()?,
        if_exists: stmt.missing_ok,
        cascade: stmt.behavior() == DropBehavior::DropCascade,
    })
}
