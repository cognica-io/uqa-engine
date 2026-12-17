//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The selected operator or function and the slot's associated types have separate identities.

use super::{
    error, invalid, oid, slots, Family, Kind, Member, MemberSlot, MemberTarget, SelectedMember,
    TypeSupportContext,
};
use crate::catalog::{index_support::lookup::Lookup, selection_work, type_support};
use uqa_sql::{
    ast::{IndexSupportFunction, IndexSupportKind, IndexSupportOperator},
    catalog::{
        access_methods::BTREE,
        index::operator_families::slots::function_types,
        operators::{declared::OperatorArguments, OperandType},
    },
    SQLError,
};

impl TypeSupportContext<'_> {
    pub(super) fn select_strategy(
        &self,
        family: &Family<'_>,
        operator: &IndexSupportOperator,
    ) -> Result<SelectedMember, SQLError> {
        let support = slots(family.method)?;
        let number = support.number(Kind::Operator, operator.strategy)?;
        let target = &operator.signature;
        let args = if target.left.is_none() && target.right.is_none() {
            let input = family.input.ok_or_else(|| {
                error(
                    "42601",
                    "operator argument types must be specified in ALTER OPERATOR FAMILY",
                )
            })?;
            OperatorArguments {
                left: Some(input),
                right: input,
            }
        } else {
            self.arguments(target, false)?
        };
        let view = self.catalog.catalog_read_view();
        let sort_family = operator
            .order_family
            .as_deref()
            .map(|name| {
                let lookup = Lookup::new(IndexSupportKind::Family, &BTREE, name)?;
                oid(lookup.resolve(&self.catalog, &view)?.oid)
            })
            .transpose()?;
        let row = self.selected_operator(&view, &target.name, args)?;
        if row.function == 0 {
            return Err(error(
                "42883",
                format!("operator {} is only a shell", row.name),
            ));
        }
        if row.left == 0 {
            return Err(invalid("index operators must be binary"));
        }
        if sort_family.is_some() {
            if !support.ordering {
                return Err(invalid(format!(
                    "access method \"{}\" does not support ordering operators",
                    family.method.name
                )));
            }
        } else if row.result != OperandType::Bool as u32 {
            return Err(invalid("index search operators must return boolean"));
        }
        let member = Member {
            slot: MemberSlot {
                family: family.oid,
                left: oid(row.left)?,
                right: oid(row.right)?,
                number,
            },
            target: MemberTarget::Operator {
                operator: oid(row.oid)?,
                sort_family,
            },
            class: None,
        };
        let temporary = view
            .snapshot()
            .definitions
            .operators
            .get(&row.oid)
            .is_some_and(|operator| operator.temporary);
        self.selected_member(member, temporary)
    }

    pub(super) fn select_support(
        &self,
        family: &Family<'_>,
        function: &IndexSupportFunction,
    ) -> Result<SelectedMember, SQLError> {
        let number = slots(family.method)?.number(Kind::Function, function.number)?;
        let selected = type_support::routine(
            self,
            &function.signature,
            type_support::Usage::IndexSupport,
            |target, view, _| {
                selection_work::inline(target.support_signature(
                    view,
                    &uqa_core::memory::ProductionControl::uncontrolled(),
                    &mut (),
                ))
            },
        )?;
        let associated = if function.types.is_empty() {
            None
        } else {
            Some(self.associate(&function.types)?.map(|t| i64::from(t.get())))
        };
        let [left, right] = function_types(
            family.method,
            number,
            selected.selection.arguments(),
            selected.selection.return_type,
            associated,
            family.input.map(|t| i64::from(t.get())),
        )?;
        let member = Member {
            slot: MemberSlot {
                family: family.oid,
                left: oid(left)?,
                right: oid(right)?,
                number,
            },
            target: MemberTarget::Function(oid(selected.oid)?),
            class: None,
        };
        self.selected_member(member, selected.temporary)
    }

    fn selected_member(&self, member: Member, temporary: bool) -> Result<SelectedMember, SQLError> {
        let s = member.slot;
        let temporary = temporary
            || self.session_type(s.left)?
            || (s.left != s.right && self.session_type(s.right)?);
        Ok(SelectedMember { member, temporary })
    }
}
