//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read one durable configuration parameter ACL under the storage reader's original allowance.

use super::{ParameterGrants, ParameterPermissions, PARAMETER_RIGHTS};
use crate::{
    ast::stored_input::{number, Input, Parts},
    catalog::security::rights::ObjectRights,
    SQLError,
};
use uqa_core::memory::ProductionControl;

impl ParameterGrants {
    pub fn read_stored(
        &mut self,
        name: &str,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<u32, SQLError> {
        let mut input = Input::new(text, *control);
        let mut parts = Parts::new(*control);
        let first = input.next()?;
        let mut row = ParameterPermissions {
            oid: 0,
            acl: Vec::new(),
        };
        input.closed_fields(first, &["oid", "acl"], [3, 3], |input, field, token| {
            if field == 0 {
                row.oid = number(token)?;
            } else {
                row.acl = parts.take(input.array(token, |input, token| {
                    input.bound_acl_entry(token, |_, mode| number(mode).map(ObjectRights))
                })?);
            }
            Ok(())
        })?;
        input.end()?;
        row.validate_header(name, control)?;
        if self.contains_key(name) {
            return Err(SQLError::Internal("duplicate parameter ACL key".into()));
        }
        for entry in &row.acl {
            control.check()?;
            if !PARAMETER_RIGHTS.admits_entry(entry) {
                return Err(SQLError::Internal("invalid parameter ACL entry".into()));
            }
        }
        let key = control.copy_text(name)?.into_budgeted().map_err(|_| {
            SQLError::Internal("parameter ACL input requires an admitted control".into())
        })?;
        let oid = row.oid;
        let row = parts.finish(row)?.into_budgeted().map_err(|_| {
            SQLError::Internal("parameter ACL input requires an admitted control".into())
        })?;
        self.insert_image_entry(key, row)?;
        Ok(oid)
    }
}
