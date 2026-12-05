//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Routine and type privileges share their stored bound endpoint fields.

use super::{boolean, Input, InputError, JsonToken};
use crate::ast::ObjectACLEntry;
use uqa_core::{
    catalog_role::{BoundACLEntry, RoleIdentity},
    memory::Produced,
};

impl<'a> Input<'a, '_> {
    pub(crate) fn bound_acl_entry<P: Copy + Default>(
        &mut self,
        first: JsonToken<'a>,
        mut privilege: impl FnMut(&mut Self, JsonToken<'a>) -> Result<P, InputError>,
    ) -> Result<Produced<BoundACLEntry<P>>, InputError> {
        let mut entry = BoundACLEntry {
            role: None,
            grantor: RoleIdentity::BOOTSTRAP,
            privileges: P::default(),
            grant_options: P::default(),
        };
        self.closed_fields(
            first,
            &["role", "grantor", "privileges", "grant_options"],
            [15, 15],
            |input, field, token| {
                match field {
                    0 if token != JsonToken::Null => {
                        entry.role = Some(input.stored_role_identity(token)?);
                    }
                    0 => (),
                    1 => entry.grantor = input.stored_role_identity(token)?,
                    2 => entry.privileges = privilege(input, token)?,
                    _ => entry.grant_options = privilege(input, token)?,
                }
                Ok(())
            },
        )?;
        Ok(self
            .control
            .finish(entry, self.control.empty_reservation())?)
    }

    pub(crate) fn stored_object_acl(
        &mut self,
        first: JsonToken<'a>,
    ) -> Result<Produced<ObjectACLEntry>, InputError> {
        let (mut role, mut grantor, mut grant_option) = (None, RoleIdentity::BOOTSTRAP, false);
        self.fields(
            first,
            &["role", "grantor", "grant_option"],
            7,
            |input, field, token| {
                match field {
                    0 if token != JsonToken::Null => {
                        role = Some(input.stored_role_identity(token)?);
                    }
                    1 => grantor = input.stored_role_identity(token)?,
                    2 => grant_option = boolean(token)?,
                    _ => (),
                }
                Ok(())
            },
        )?;
        Ok(self.control.finish(
            ObjectACLEntry {
                role,
                grantor,
                grant_option,
            },
            self.control.empty_reservation(),
        )?)
    }
}
