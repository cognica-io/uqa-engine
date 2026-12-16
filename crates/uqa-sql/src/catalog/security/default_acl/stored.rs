//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{DefaultACLKey, DefaultACLObject, DefaultACLRow, DefaultACLs, DefaultRights};
use crate::{
    ast::stored_input::{number, Input, InputError, Parts},
    catalog::roles::{identity::RoleSubject, RoleDefinitions},
    SQLError,
};
use uqa_core::{
    catalog_role::{BoundACLEntry, RoleIdentity},
    json::JsonToken,
    memory::{Budgeted, Produced, ProductionControl},
};

impl DefaultACLObject {
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            b'r' => Some(Self::Table),
            b'S' => Some(Self::Sequence),
            b'f' => Some(Self::Routine),
            b'T' => Some(Self::Type),
            b'n' => Some(Self::Schema),
            b'L' => Some(Self::LargeObject),
            _ => None,
        }
    }
}

impl DefaultACLRow {
    pub(crate) fn validate_header(&self, key: DefaultACLKey) -> Result<(), SQLError> {
        if self.oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID
            || !key.owner.is_valid()
            || key.object.check_namespace(key.namespace).is_err()
            || self.acl == key.baseline()
        {
            return Err(SQLError::Internal("invalid default ACL tuple".into()));
        }
        Ok(())
    }
}

impl DefaultACLKey {
    pub(crate) fn validate_entry(
        self,
        entry: &BoundACLEntry<DefaultRights>,
        previous: Option<&BoundACLEntry<DefaultRights>>,
    ) -> Result<(), SQLError> {
        if previous.is_some_and(|prior| prior.role >= entry.role)
            || entry.grantor != self.owner
            || !self.object.rights().admits_entry(entry)
        {
            return Err(SQLError::Internal("invalid default ACL grant".into()));
        }
        Ok(())
    }
}
impl DefaultACLs {
    /// The metadata key contains the numeric endpoints. The tuple carries the full role incarnations and is admitted before publication.
    pub fn read_stored(
        &mut self,
        text: &str,
        roles: &RoleDefinitions,
        control: &ProductionControl<'_>,
    ) -> Result<DefaultACLKey, SQLError> {
        let mut input = Input::new(text, *control);
        let first = input.next()?;
        let mut parts = Parts::new(*control);
        let (mut owner, mut namespace, mut code, mut oid, mut acl) =
            (RoleIdentity::BOOTSTRAP, 0, 0u8, 0, Vec::new());
        input.closed_fields(
            first,
            &["owner", "namespace", "object", "oid", "acl"],
            [31, 31],
            |input, pos, token| {
                match pos {
                    0 => owner = input.stored_role_identity(token)?,
                    1 => namespace = number(token)?,
                    2 => code = number(token)?,
                    3 => oid = number(token)?,
                    _ => acl = parts.take(input.array(token, Input::rights_grant)?),
                }
                Ok(())
            },
        )?;
        input.end()?;
        let key = DefaultACLKey {
            owner,
            namespace,
            object: DefaultACLObject::from_code(code)
                .ok_or_else(|| SQLError::Internal("invalid default ACL object class".into()))?,
        };
        let row = DefaultACLRow {
            oid,
            temporary: false,
            acl,
        };
        row.validate_header(key)?;
        let check_role = |role: RoleIdentity| {
            role.role_name(roles).map(|_| ()).ok_or_else(|| {
                SQLError::Internal("default ACL references an unknown role incarnation".into())
            })
        };
        check_role(owner)?;
        let mut previous = None;
        for entry in &row.acl {
            control.check()?;
            key.validate_entry(entry, previous)?;
            if let Some(role) = entry.role {
                check_role(role)?;
            }
            previous = Some(entry);
        }
        if self.contains_key(&key) {
            return Err(SQLError::Internal("duplicate default ACL key".into()));
        }
        let row = parts.finish(row)?.into_budgeted().map_err(|_| {
            SQLError::Internal("default ACL input requires an admitted control".into())
        })?;
        self.insert_image_entry(Budgeted::new(key, self.budget().empty_reservation()), row)?;
        Ok(key)
    }
}

impl<'a> Input<'a, '_> {
    pub(crate) fn rights_grant(
        &mut self,
        first: JsonToken<'a>,
    ) -> Result<Produced<BoundACLEntry<DefaultRights>>, InputError> {
        self.bound_acl_entry(first, |_, token| number(token).map(DefaultRights))
    }
}
