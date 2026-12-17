//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve each member once against the class input or an explicit pair of types.

mod selection;

use super::{
    creation::slots, error, oid, Changes, IndexSupport, Lookup, SupportObject, TypeSupportContext,
};
use std::num::NonZeroU32;
use uqa_sql::{
    ast::{IndexMemberKind as Kind, IndexSupportMember as Item, IndexSupportSlot, WrittenType},
    catalog::{
        access_methods::AccessMethod,
        index::operator_families::{
            declared::{Member, MemberSlot, MemberTarget},
            slots::{invalid, Attachment},
        },
    },
    SQLError,
};

type Identity = NonZeroU32;
type Pair = [Identity; 2];

struct Family<'a> {
    method: &'a AccessMethod,
    oid: Identity,
    input: Option<Identity>,
}

pub(super) struct PreparedMembers<'a> {
    family: Family<'a>,
    pub key: Option<Identity>,
    members: Vec<SelectedMember>,
}

#[derive(Clone, Copy)]
struct SelectedMember {
    member: Member,
    temporary: bool,
}

impl PreparedMembers<'_> {
    pub(super) fn requires_temporary_class(&self) -> bool {
        self.members
            .iter()
            .any(|entry| entry.temporary && self.family.owns(entry.member))
    }
}

impl Family<'_> {
    fn owns(&self, member: Member) -> bool {
        match member.attachment(self.method.oid) {
            Attachment::Family => false,
            Attachment::MatchingClass => self.input == Some(member.slot.left),
            Attachment::Required | Attachment::Declared => true,
        }
    }

    fn attach(&self, catalog: &IndexSupport, class: Option<Identity>, member: &mut Member) {
        member.class = if self.owns(*member) {
            class
        } else if member.attachment(self.method.oid) == Attachment::MatchingClass {
            catalog
                .classes()
                .find(|row| row.family == self.oid.get() && row.input == member.slot.left.get())
                .and_then(|row| Identity::new(row.identity.oid))
        } else {
            None
        };
    }
}

fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Operator => "operator",
        Kind::Function => "function",
    }
}

fn existing(catalog: &IndexSupport, kind: Kind, slot: MemberSlot) -> Option<u32> {
    let matches = |family, left, right, number| {
        slot.family.get() == family
            && slot.left.get() == left
            && slot.right.get() == right
            && slot.number == number
    };
    match kind {
        Kind::Operator => catalog
            .family_operators()
            .find(|o| matches(o.family, o.left_type, o.right_type, o.strategy))
            .map(|o| o.oid),
        Kind::Function => catalog
            .support_procedures()
            .find(|p| matches(p.family, p.left_type, p.right_type, p.number))
            .map(|p| p.oid),
    }
}

impl TypeSupportContext<'_> {
    pub(super) fn session_type(&self, oid: Identity) -> Result<bool, SQLError> {
        let binding = &self.types.binding;
        let ty = uqa_sql::schema::type_objects::ResolvedTypeObject::by_oid(binding, oid.get());
        Ok(ty.persistence(binding)? == uqa_sql::ast::RelationPersistence::Temporary)
    }

    fn associate(&self, types: &[WrittenType]) -> Result<Pair, SQLError> {
        match types {
            [one] => Ok([self.operator_type(one, true)?; 2]),
            [left, right] => Ok([
                self.operator_type(left, true)?,
                self.operator_type(right, true)?,
            ]),
            _ => Err(error(
                "42601",
                "one or two argument types must be specified",
            )),
        }
    }

    fn pair_names(&self, slot: MemberSlot) -> Result<String, SQLError> {
        let left = self.routine_types.format_type_oid(slot.left.get())?;
        let right = self.routine_types.format_type_oid(slot.right.get())?;
        Ok(format!("({left},{right})"))
    }

    pub(super) fn prepare_members<'a>(
        &self,
        method: &'a AccessMethod,
        family: Identity,
        input: Option<Identity>,
        items: &[Item],
    ) -> Result<PreparedMembers<'a>, SQLError> {
        let support = slots(method)?;
        let selected = Family {
            method,
            oid: family,
            input,
        };
        let mut key = None;
        let mut members = Vec::with_capacity(items.len());
        for item in items {
            let entry = match item {
                Item::Operator(operator) => self.select_strategy(&selected, operator)?,
                Item::Function(function) => self.select_support(&selected, function)?,
                Item::Storage(ty) if input.is_some() => {
                    if key.is_some() {
                        return Err(invalid("storage type specified more than once"));
                    }
                    key = Some(self.operator_type(ty, true)?);
                    continue;
                }
                Item::Storage(_) => {
                    return Err(error(
                        "42601",
                        "STORAGE cannot be specified in ALTER OPERATOR FAMILY",
                    ))
                }
            };
            let member = entry.member;
            if members.iter().any(|m: &SelectedMember| {
                m.member.kind() == member.kind() && m.member.slot == member.slot
            }) {
                return Err(invalid(format!(
                    "{} number {} for {} appears more than once",
                    label(member.kind()),
                    member.slot.number,
                    self.pair_names(member.slot)?
                )));
            }
            members.push(entry);
        }
        if key == input {
            key = None;
        } else if key.is_some() && !support.storage {
            return Err(invalid(format!(
                "storage type cannot be different from data type for access method \"{}\"",
                method.name
            )));
        }
        Ok(PreparedMembers {
            family: selected,
            key,
            members,
        })
    }

    pub(super) fn install_members(
        &self,
        changes: &mut Changes<'_>,
        class: Option<Identity>,
        prepared: PreparedMembers<'_>,
    ) -> Result<(), SQLError> {
        for kind in [Kind::Operator, Kind::Function] {
            for SelectedMember {
                mut member,
                temporary,
            } in prepared
                .members
                .iter()
                .copied()
                .filter(|m| m.member.kind() == kind)
            {
                prepared.family.attach(&changes.next, class, &mut member);
                self.write_member(changes, &prepared.family, member, temporary)?;
            }
        }
        Ok(())
    }

    fn write_member(
        &self,
        changes: &mut Changes<'_>,
        selected: &Family<'_>,
        member: Member,
        temporary: bool,
    ) -> Result<(), SQLError> {
        let catalog = &changes.next;
        let slot = member.slot;
        if existing(catalog, member.kind(), slot).is_some() {
            let family = catalog
                .families()
                .find(|f| f.oid == slot.family.get())
                .ok_or_else(|| SQLError::Internal("missing operator family".into()))?;
            return Err(error(
                "42710",
                format!(
                    "{} {}{} already exists in operator family \"{}\"",
                    label(member.kind()),
                    slot.number,
                    self.pair_names(slot)?,
                    family.name
                ),
            ));
        }
        if let MemberTarget::Operator {
            operator,
            sort_family,
        } = member.target
        {
            if catalog.family_operators().any(|o| {
                o.family == slot.family.get()
                    && o.operator == operator.get()
                    && (o.sort_family != 0) == sort_family.is_some()
            }) {
                return Err(error(
                    "23505",
                    "duplicate key value violates unique constraint \"pg_amop_opr_fam_index\"",
                ));
            }
        }
        changes.create(
            self,
            selected.method.oid,
            SupportObject::Member(member),
            temporary,
        )?;
        Ok(())
    }

    pub(super) fn drop_members(
        &self,
        target: &Lookup<'_>,
        family: Identity,
        items: &[IndexSupportSlot],
    ) -> Result<(), SQLError> {
        let support = slots(target.method)?;
        let mut wanted = Vec::with_capacity(items.len());
        for item in items {
            let [left, right] = self.associate(&item.types)?;
            let slot = MemberSlot {
                family,
                left,
                right,
                number: support.number(item.kind, item.number)?,
            };
            if wanted.contains(&(item.kind, slot)) {
                return Err(invalid(format!(
                    "{} number {} for {} appears more than once",
                    label(item.kind),
                    slot.number,
                    self.pair_names(slot)?
                )));
            }
            wanted.push((item.kind, slot));
        }
        crate::schema::deletion::perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| {
                let retained = self.catalog.catalog_read_view();
                let catalog = &retained.snapshot().definitions.index_support;
                wanted
                    .iter()
                    .map(|&(kind, slot)| {
                        let Some(id) = existing(catalog, kind, slot) else {
                            return Err(error(
                                "42704",
                                format!(
                                    "{} {}{} does not exist in operator family \"{}\"",
                                    label(kind),
                                    slot.number,
                                    self.pair_names(slot)?,
                                    target.name
                                ),
                            ));
                        };
                        Ok(uqa_sql::catalog::dependencies::ObjectAddress::whole(
                            kind.catalog_class(),
                            id,
                        ))
                    })
                    .collect()
            },
            false,
        )
    }
}
