//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Class ownership and loose family membership determine dependency strength.

use super::{DependencyBuilder, References};
use uqa_sql::{
    catalog::{
        dependencies::{
            DependencyKind as Kind, ObjectAddress, NAMESPACE_CLASS, OPERATOR_CLASS, OPFAMILY_CLASS,
            PROCEDURE_CLASS, TYPE_CLASS,
        },
        index::operator_families::declared::{Member, MemberTarget, SupportObject},
    },
    SQLError,
};

impl DependencyBuilder<'_> {
    pub(super) fn record_index_support(&mut self) -> Result<(), SQLError> {
        for row in self.catalog.snapshot().definitions.index_support.values() {
            let address = row.address();
            if let Some((_, named)) = row.object.declaration() {
                self.recorder.record(
                    address,
                    ObjectAddress::whole(NAMESPACE_CLASS, named.namespace.get()),
                    Kind::Normal,
                );
            }
            match row.object {
                SupportObject::Family(_) => {}
                SupportObject::Class(class) => {
                    self.recorder.record(
                        address,
                        ObjectAddress::whole(OPFAMILY_CLASS, class.family.get()),
                        Kind::Auto,
                    );
                    for ty in [Some(class.input), class.key].into_iter().flatten() {
                        self.recorder.record(
                            address,
                            ObjectAddress::whole(TYPE_CLASS, ty.get()),
                            Kind::Normal,
                        );
                    }
                }
                SupportObject::Member(member) => {
                    let (owner_kind, usage_kind) = if member.required(row.method) {
                        (Kind::Internal, Kind::Normal)
                    } else {
                        (Kind::Auto, Kind::Auto)
                    };
                    self.recorder.record(address, member.owner(), owner_kind);
                    let references = self.member_references(member)?;
                    self.recorder
                        .record_references(address, references, usage_kind);
                }
            }
        }
        Ok(())
    }

    fn member_references(&self, member: Member) -> Result<References, SQLError> {
        let mut references = References::default();
        match member.target {
            MemberTarget::Operator {
                operator,
                sort_family,
            } => {
                references.add(ObjectAddress::whole(OPERATOR_CLASS, operator.get()));
                if let Some(sort) = sort_family {
                    references.add(ObjectAddress::whole(OPFAMILY_CLASS, sort.get()));
                }
            }
            MemberTarget::Function(function) => {
                references.add(ObjectAddress::whole(PROCEDURE_CLASS, function.get()));
                // The function already depends on its declared argument types.
                let routine = self.catalog.sql_function_by_oid(function.get())?;
                for ty in [member.slot.left, member.slot.right] {
                    let implied = routine.is_some_and(|f| {
                        f.def.params.iter().any(|p| {
                            uqa_sql::ast::CreateFunction::is_identity_param(p)
                                && super::super::catalog_routine_type_oid(
                                    self.catalog,
                                    &p.type_name,
                                ) == i64::from(ty.get())
                        })
                    });
                    if !implied {
                        references.add(ObjectAddress::whole(TYPE_CLASS, ty.get()));
                    }
                }
            }
        }
        Ok(references)
    }
}
