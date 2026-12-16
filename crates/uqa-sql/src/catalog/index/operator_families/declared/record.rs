//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Each key and fixed-width record travels unchanged through both backup paths.
//! A round trip checks unused fields and padding as well as the discriminant.

use super::{
    Class, Member, MemberSlot, MemberTarget, NamedSupport, StoredIndexSupport, StoredName,
    SupportObject,
};
use crate::{
    ast::IndexMemberKind,
    catalog::{
        access_methods::{AccessMethodKind, AccessMethodOID},
        dependencies::{OPCLASS_CLASS, OPFAMILY_CLASS},
        named_definitions::fixed::{read_bytes, write_bytes, ID_WORDS, NAME_WORDS},
    },
};
use std::num::NonZeroU32;
use uqa_core::catalog_role::RoleIdentity;

impl StoredIndexSupport {
    const HEADER: usize = 10;
    pub const WIDTH: usize = Self::HEADER + ID_WORDS + NAME_WORDS;

    #[must_use]
    pub fn fields(self, key: u32) -> [u32; Self::WIDTH] {
        debug_assert_eq!(self.oid.get(), key);
        let mut fields = [0; Self::WIDTH];
        let (header, tail) = fields
            .split_first_chunk_mut::<{ Self::HEADER }>()
            .expect("support header");
        let [oid, relation, method, parent, first, second, slot, referent, sort, class] = header;
        *oid = key;
        *relation = self.address().class_id;
        *method = self.method.0;
        if let Some((_, decl)) = self.object.declaration() {
            *first = decl.namespace.get();
            *second = u32::try_from(decl.owner.oid).expect("owner OID");
            let (id, name) = tail.split_at_mut(ID_WORDS);
            write_bytes(&decl.owner.object_id, id);
            write_bytes(decl.name.bytes(), name);
        }
        match self.object {
            SupportObject::Family(_) => {}
            SupportObject::Class(row) => {
                *parent = row.family.get();
                *slot = u32::from(row.is_default);
                *referent = row.input.get();
                *sort = row.key.map_or(0, NonZeroU32::get);
            }
            SupportObject::Member(row) => {
                *parent = row.slot.family.get();
                *first = row.slot.left.get();
                *second = row.slot.right.get();
                *slot = u32::try_from(row.slot.number).expect("positive member number");
                *class = row.class.map_or(0, NonZeroU32::get);
                match row.target {
                    MemberTarget::Function(proc) => *referent = proc.get(),
                    MemberTarget::Operator {
                        operator,
                        sort_family,
                    } => {
                        *referent = operator.get();
                        *sort = sort_family.map_or(0, NonZeroU32::get);
                    }
                }
            }
        }
        fields
    }

    #[must_use]
    pub fn from_fields(fields: [u32; Self::WIDTH]) -> Option<(u32, Self)> {
        let (header, tail) = fields.split_first_chunk::<{ Self::HEADER }>()?;
        let [oid, relation, method, parent, first, second, slot, referent, sort, class] = *header;
        let method = AccessMethodOID(method);
        if method.resolve()?.kind != AccessMethodKind::Index {
            return None;
        }
        let named = || {
            let (id, name) = tail.split_at(ID_WORDS);
            let owner = RoleIdentity {
                oid: i64::from(second),
                object_id: read_bytes(id),
            };
            owner.is_valid().then_some(NamedSupport {
                namespace: NonZeroU32::new(first)?,
                owner,
                name: StoredName::from_bytes(read_bytes(name))?,
            })
        };
        let object = match relation {
            OPFAMILY_CLASS => SupportObject::Family(named()?),
            OPCLASS_CLASS => SupportObject::Class(Class {
                declaration: named()?,
                family: NonZeroU32::new(parent)?,
                input: NonZeroU32::new(referent)?,
                key: NonZeroU32::new(sort),
                is_default: slot != 0,
            }),
            _ => {
                let referent = NonZeroU32::new(referent)?;
                let target = if relation == IndexMemberKind::Operator.catalog_class() {
                    MemberTarget::Operator {
                        operator: referent,
                        sort_family: NonZeroU32::new(sort),
                    }
                } else if relation == IndexMemberKind::Function.catalog_class() {
                    MemberTarget::Function(referent)
                } else {
                    return None;
                };
                let slot = MemberSlot {
                    family: NonZeroU32::new(parent)?,
                    left: NonZeroU32::new(first)?,
                    right: NonZeroU32::new(second)?,
                    number: i16::try_from(NonZeroU32::new(slot)?.get()).ok()?,
                };
                SupportObject::Member(Member {
                    slot,
                    target,
                    class: NonZeroU32::new(class),
                })
            }
        };
        let row = Self {
            oid: NonZeroU32::new(oid)?,
            method,
            object,
            temporary: false,
        };
        (row.fields(oid) == fields).then_some((oid, row))
    }
}
