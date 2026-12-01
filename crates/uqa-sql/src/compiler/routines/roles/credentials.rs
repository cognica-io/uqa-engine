//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::def_elem_string;
use crate::{
    ast::{RoleCredentialOptions, RolePassword},
    SQLError,
};
use pg_query::protobuf::DefElem;

pub(super) fn assign(
    options: &mut RoleCredentialOptions,
    element: &DefElem,
) -> Result<bool, SQLError> {
    match element.defname.as_str() {
        "password" if options.password.is_none() => {
            options.password = Some(if element.arg.is_some() {
                RolePassword::Value(def_elem_string(element)?)
            } else {
                RolePassword::Null
            });
        }
        "validUntil" if options.valid_until.is_none() => {
            options.valid_until = Some(def_elem_string(element)?);
        }
        "password" | "validUntil" => {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: "conflicting or redundant options".into(),
            });
        }
        _ => return Ok(false),
    }
    Ok(true)
}
