//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore one large object catalog tuple from the persistent provider's metadata record.

use super::{LargeObjectMetadata, LargeObjectPrivileges, LargeObjects};
use crate::{
    ast::stored_input::{boolean, Input, InputError, Parts},
    SQLError,
};
use uqa_core::{
    catalog_role::RoleIdentity,
    json::JsonToken,
    memory::{Budgeted, ProductionControl},
};

impl LargeObjects {
    pub fn read_stored(
        &mut self,
        oid: u32,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if oid == 0 || self.contains_key(&oid) {
            return Err(SQLError::Internal(
                "invalid or duplicate large object OID".into(),
            ));
        }
        let mut input = Input::new(text, *control);
        let first = input.next()?;
        let mut parts = Parts::new(*control);
        let mut metadata = LargeObjectMetadata {
            owner: RoleIdentity::BOOTSTRAP,
            acl: None,
        };
        input.closed_fields(first, &["owner", "acl"], [3, 3], |input, field, token| {
            if field == 0 {
                metadata.owner = input.stored_role_identity(token)?;
            } else if token != JsonToken::Null {
                metadata.acl = Some(parts.take(input.array(token, |input, token| {
                    input.bound_acl_entry(token, large_object_privileges)
                })?));
            }
            Ok(())
        })?;
        input.end()?;
        let row = parts.finish(metadata)?.into_budgeted().map_err(|_| {
            SQLError::Internal("large object metadata input requires an admitted control".into())
        })?;
        self.insert_image_entry(Budgeted::new(oid, self.budget().empty_reservation()), row)
    }
}

fn large_object_privileges<'a>(
    input: &mut Input<'a, '_>,
    token: JsonToken<'a>,
) -> Result<LargeObjectPrivileges, InputError> {
    let mut value = LargeObjectPrivileges::default();
    input.closed_fields(token, &["select", "update"], [3, 3], |_, field, token| {
        if field == 0 {
            value.select = boolean(token)?;
        } else {
            value.update = boolean(token)?;
        }
        Ok(())
    })?;
    Ok(value)
}
