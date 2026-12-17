//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed field descriptors borrow original text and encode scalar identities explicitly.

use crate::{
    ast::{ObjectACLEntry, RelationPersistence, RoleAttribute},
    catalog::{
        roles::{
            identity::RoleBinding, RoleDefinition, RoleIdentity, RoleMembership, RoleMembershipKey,
        },
        security::{
            database::DatabasePrivileges, sequence_registry::SequenceAuthority, BoundSchemaSecurity,
        },
    },
    SQLError,
};
use uqa_core::{
    catalog_acl::TablePrivileges, catalog_role::BoundACLEntry, catalog_schema::SchemaPrivileges,
    catalog_sequence::SequencePrivileges, RelationIdentity,
};

mod column_types;
mod foreign_wrappers;
mod functions;
mod metadata;
mod structured_types;

const SCALAR_BYTES: usize = 40;

#[derive(Clone, Copy)]
pub(super) enum Field<'a> {
    Bytes(&'a [u8]),
    Scalar([u8; SCALAR_BYTES], usize),
}
impl Field<'_> {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Scalar(bytes, length) => &bytes[..*length],
        }
    }
}

const FIELD_COUNT: usize = 24;
pub(super) struct Fields<'a> {
    values: [Field<'a>; FIELD_COUNT],
    count: usize,
    position: usize,
}
impl<'a> Fields<'a> {
    pub fn new() -> Self {
        Self {
            values: [Field::Bytes(&[]); FIELD_COUNT],
            count: 0,
            position: 0,
        }
    }
    fn push(&mut self, field: Field<'a>) {
        self.values[self.count] = field;
        self.count += 1;
    }
    pub(super) fn next_fixed<K: Copy + 'a, T: Copy + 'a, const N: usize>(
        &mut self,
        entries: &mut impl Iterator<Item = (&'a K, &'a T)>,
        encode: impl FnOnce(T, K) -> [u32; N],
    ) -> Option<()> {
        let (&key, &record) = entries.next()?;
        self.fixed_record(encode(record, key));
        Some(())
    }

    pub(super) fn fixed_record<const N: usize>(&mut self, fields: [u32; N]) {
        const WORD_BYTES: usize = std::mem::size_of::<u32>();
        const WORDS: usize = SCALAR_BYTES / WORD_BYTES;
        const {
            assert!(N.div_ceil(WORDS) <= FIELD_COUNT);
        }
        for words in fields.chunks(WORDS) {
            let mut bytes = [0; SCALAR_BYTES];
            for (slot, word) in bytes.as_chunks_mut::<WORD_BYTES>().0.iter_mut().zip(words) {
                *slot = word.to_le_bytes();
            }
            self.push(Field::Scalar(bytes, std::mem::size_of_val(words)));
        }
    }

    pub fn scalar<const N: usize>(&mut self, bytes: [u8; N]) {
        let mut value = [0; SCALAR_BYTES];
        value[..N].copy_from_slice(&bytes);
        self.push(Field::Scalar(value, N));
    }
    pub fn count(&mut self, count: usize) {
        self.scalar((count as u64).to_le_bytes());
    }
    pub fn flag(&mut self, value: bool) {
        self.scalar([u8::from(value)]);
    }
    pub fn text(&mut self, value: &'a str) {
        self.blob(value.as_bytes());
    }
    pub fn bytes(&mut self, value: &'a [u8]) {
        self.push(Field::Bytes(value));
    }
    pub fn blob(&mut self, value: &'a [u8]) {
        self.count(value.len());
        self.push(Field::Bytes(value));
    }
    pub fn optional_tuple_location(&mut self, value: Option<uqa_core::TupleLocation>) {
        self.flag(value.is_some());
        if let Some(location) = value {
            self.scalar(location.to_le_bytes());
        }
    }
    pub fn optional_text(&mut self, value: Option<&'a str>) {
        self.flag(value.is_some());
        if let Some(value) = value {
            self.text(value);
        }
    }
    pub fn optional_u32(&mut self, value: Option<u32>) {
        self.flag(value.is_some());
        if let Some(value) = value {
            self.scalar(value.to_le_bytes());
        }
    }
    pub fn optional_incarnation(&mut self, value: Option<[u8; 16]>) {
        self.flag(value.is_some());
        if let Some(value) = value {
            self.scalar(value);
        }
    }
    pub fn identity(&mut self, value: RoleIdentity) {
        self.scalar(value.oid.to_le_bytes());
        self.scalar(value.object_id);
    }
    pub fn optional_role(&mut self, role: Option<RoleIdentity>) {
        self.flag(role.is_some());
        if let Some(role) = role {
            self.identity(role);
        }
    }
    pub fn binding(&mut self, value: &'a RoleBinding) {
        let RoleBinding {
            name,
            oid,
            object_id,
            ..
        } = value;
        self.text(name);
        self.scalar(oid.to_le_bytes());
        self.scalar(*object_id);
    }
    pub fn rights_entry(
        &mut self,
        entry: &BoundACLEntry<crate::catalog::security::rights::ObjectRights>,
        explicit_grantor: bool,
    ) {
        self.optional_role(entry.role);
        if explicit_grantor {
            self.identity(entry.grantor);
        }
        self.scalar(entry.privileges.0.to_le_bytes());
        self.scalar(entry.grant_options.0.to_le_bytes());
    }
    pub fn acl<P: Privileges>(&mut self, value: &BoundACLEntry<P>) {
        let BoundACLEntry {
            role,
            grantor,
            privileges,
            grant_options,
        } = value;
        self.optional_role(*role);
        self.identity(*grantor);
        self.scalar([privileges.bits(), grant_options.bits()]);
    }
    pub fn object_acl(&mut self, value: &ObjectACLEntry) {
        let ObjectACLEntry {
            role,
            grantor,
            grant_option,
        } = value;
        self.optional_role(*role);
        self.identity(*grantor);
        self.flag(*grant_option);
    }
    pub fn schema(&mut self, key: &'a str, schema: &'a BoundSchemaSecurity) {
        let BoundSchemaSecurity {
            tuple,
            role_owner,
            acl,
        } = schema;
        self.text(key);
        self.scalar([tuple.map_or(0, |tuple| if tuple.location.is_some() { 2 } else { 1 })]);
        if let Some(tuple) = tuple {
            let uqa_core::catalog_schema::SchemaTupleIdentity {
                oid,
                object_id,
                revision,
                location,
            } = tuple;
            self.scalar(oid.to_le_bytes());
            self.scalar(*object_id);
            self.scalar(*revision);
            if let Some(location) = location {
                self.scalar(location.to_le_bytes());
            }
        }
        self.identity(*role_owner);
        self.flag(acl.is_some());
        if let Some(acl) = acl {
            self.count(acl.len());
        }
    }
    pub fn sequence_authority(
        &mut self,
        relation: &'a RelationIdentity,
        authority: &'a SequenceAuthority,
    ) -> Result<(), SQLError> {
        self.text(&relation.schema);
        self.text(&relation.name);
        self.scalar([match authority.persistence() {
            RelationPersistence::Permanent => 0,
            RelationPersistence::Unlogged => 1,
            RelationPersistence::Temporary => {
                return Err(super::invalid("temporary sequence authority"));
            }
        }]);
        let security = authority.security();
        self.identity(security.role_owner);
        self.flag(security.acl.is_some());
        if let Some(acl) = &security.acl {
            self.count(acl.len());
        }
        Ok(())
    }
    pub fn role(&mut self, key: &'a str, role: &'a RoleDefinition) {
        let RoleDefinition {
            oid,
            object_id,
            revision,
            name,
            attributes,
            connection_limit,
            password,
            valid_until,
        } = role;
        self.text(key);
        self.scalar(oid.to_le_bytes());
        self.scalar(*object_id);
        self.scalar(revision.to_le_bytes());
        self.text(name);
        let bits = attributes
            .iter()
            .fold(0, |bits, attribute| bits | attribute_bit(*attribute));
        // Older role tuples end at the connection limit. Only a tuple with credential fields carries the extension bit and presence flags.
        let flags = u8::from(password.is_some()) | (u8::from(valid_until.is_some()) << 1);
        let extension = if flags == 0 { 0 } else { ROLE_CREDENTIALS_FLAG };
        self.scalar([bits | extension]);
        self.scalar(connection_limit.to_le_bytes());
        if flags != 0 {
            self.scalar([flags]);
            if let Some(password) = password {
                self.text(password);
            }
            if let Some(micros) = valid_until {
                self.scalar(micros.to_le_bytes());
            }
        }
    }
    pub fn membership(&mut self, key: &RoleMembershipKey, membership: &'a RoleMembership) {
        let RoleMembershipKey {
            role,
            member,
            grantor,
        } = key;
        for identity in [role, member, grantor] {
            self.identity(*identity);
        }
        let RoleMembership {
            oid,
            role,
            member,
            grantor,
            admin_option,
            inherit_option,
            set_option,
        } = membership;
        self.scalar(oid.to_le_bytes());
        for binding in [role, member, grantor] {
            self.binding(binding);
        }
        self.scalar([u8::from(*admin_option)
            | (u8::from(*inherit_option) << 1)
            | (u8::from(*set_option) << 2)]);
    }
    pub fn next(&mut self) -> Option<Field<'a>> {
        if self.position == self.count {
            return None;
        }
        let field = self.values[self.position];
        self.position += 1;
        Some(field)
    }
}

pub(super) const ROLE_CREDENTIALS_FLAG: u8 = 0x80;

macro_rules! role_attribute_bits {
    ($($attribute:ident => $bit:literal),+ $(,)?) => {
        fn attribute_bit(attribute: RoleAttribute) -> u8 {
            match attribute { $(RoleAttribute::$attribute => $bit,)+ }
        }

        pub(super) const ROLE_ATTRIBUTE_BITS: &[(RoleAttribute, u8)] = &[
            $((RoleAttribute::$attribute, $bit)),+
        ];
    };
}

role_attribute_bits! {
    Superuser => 1,
    Inherit => 2,
    CreateRole => 4,
    CreateDatabase => 8,
    Login => 16,
    Replication => 32,
    BypassRLS => 64,
}

pub(super) trait Privileges: Sized {
    fn bits(&self) -> u8;
    fn from_bits(bits: u8) -> Option<Self>;
}
impl Privileges for crate::catalog::security::large_objects::LargeObjectPrivileges {
    fn bits(&self) -> u8 {
        self.mask()
    }
    fn from_bits(bits: u8) -> Option<Self> {
        (bits & !3 == 0).then_some(Self {
            select: bits & 1 != 0,
            update: bits & 2 != 0,
        })
    }
}
impl Privileges for SequencePrivileges {
    fn bits(&self) -> u8 {
        let Self {
            select,
            update,
            usage,
        } = self;
        u8::from(*select) | (u8::from(*update) << 1) | (u8::from(*usage) << 2)
    }
    fn from_bits(bits: u8) -> Option<Self> {
        (bits & !7 == 0).then_some(Self {
            select: bits & 1 != 0,
            update: bits & 2 != 0,
            usage: bits & 4 != 0,
        })
    }
}
impl Privileges for SchemaPrivileges {
    fn bits(&self) -> u8 {
        let Self { usage, create } = self;
        u8::from(*usage) | (u8::from(*create) << 1)
    }
    fn from_bits(bits: u8) -> Option<Self> {
        (bits & !3 == 0).then_some(Self {
            usage: bits & 1 != 0,
            create: bits & 2 != 0,
        })
    }
}
impl Privileges for DatabasePrivileges {
    fn bits(&self) -> u8 {
        let Self {
            connect,
            create,
            temporary,
        } = self;
        u8::from(*connect) | (u8::from(*create) << 1) | (u8::from(*temporary) << 2)
    }
    fn from_bits(bits: u8) -> Option<Self> {
        (bits & !7 == 0).then_some(Self {
            connect: bits & 1 != 0,
            create: bits & 2 != 0,
            temporary: bits & 4 != 0,
        })
    }
}

impl Privileges for TablePrivileges {
    fn bits(&self) -> u8 {
        let Self {
            select,
            insert,
            update,
            delete,
            truncate,
            references,
            trigger,
            maintain,
        } = self;
        u8::from(*select)
            | (u8::from(*insert) << 1)
            | (u8::from(*update) << 2)
            | (u8::from(*delete) << 3)
            | (u8::from(*truncate) << 4)
            | (u8::from(*references) << 5)
            | (u8::from(*trigger) << 6)
            | (u8::from(*maintain) << 7)
    }
    fn from_bits(bits: u8) -> Option<Self> {
        Some(Self {
            select: bits & 1 != 0,
            insert: bits & 2 != 0,
            update: bits & 4 != 0,
            delete: bits & 8 != 0,
            truncate: bits & 16 != 0,
            references: bits & 32 != 0,
            trigger: bits & 64 != 0,
            maintain: bits & 128 != 0,
        })
    }
}
