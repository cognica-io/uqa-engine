//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A single view of built-in and declared index support for binding and projection.

use super::{
    declared::{IndexSupport, SupportObject},
    FamilyOperator, SupportProcedure, OPERATOR_FAMILIES, SUPPORT_PROCEDURES,
};
use crate::catalog::{
    builtin_routines::AGEIndexFamily, index::operator_classes::builtin_operator_classes,
    oids::schema_oid, AG_CATALOG_SCHEMA, PG_CATALOG_SCHEMA,
};
use uqa_core::catalog_role::RoleIdentity;

#[derive(Clone, Copy)]
pub struct SupportIdentity<'a> {
    pub oid: u32,
    pub method: u32,
    pub name: &'a str,
    pub namespace: i64,
    pub owner: RoleIdentity,
}

#[derive(Clone, Copy)]
pub struct ClassRow<'a> {
    pub identity: SupportIdentity<'a>,
    pub family: u32,
    pub input: u32,
    pub default: bool,
    pub key: u32,
}

impl<'a> SupportIdentity<'a> {
    fn builtin(oid: u32, method: u32, name: &'static str, schema: &str) -> Self {
        Self {
            oid,
            method,
            name,
            namespace: schema_oid(schema),
            owner: RoleIdentity::BOOTSTRAP,
        }
    }

    fn declared(oid: u32, method: u32, named: &'a super::declared::NamedSupport) -> Self {
        Self {
            oid,
            method,
            name: named.name.as_str(),
            namespace: i64::from(named.namespace.get()),
            owner: named.owner,
        }
    }
}

impl IndexSupport {
    pub fn families(&self) -> impl Iterator<Item = SupportIdentity<'_>> {
        OPERATOR_FAMILIES
            .iter()
            .map(|f| SupportIdentity::builtin(f.oid, f.method, f.name, PG_CATALOG_SCHEMA))
            .chain(AGEIndexFamily::all().map(|family| {
                SupportIdentity::builtin(
                    family.family_oid(),
                    family.method.oid.0,
                    family.name,
                    AG_CATALOG_SCHEMA,
                )
            }))
            .chain(self.values().filter_map(|row| {
                let SupportObject::Family(named) = &row.object else {
                    return None;
                };
                Some(SupportIdentity::declared(
                    row.oid.get(),
                    row.method.0,
                    named,
                ))
            }))
    }

    pub fn classes(&self) -> impl Iterator<Item = ClassRow<'_>> {
        builtin_operator_classes()
            .map(|c| ClassRow {
                identity: SupportIdentity::builtin(c.oid, c.method, c.name, c.schema),
                family: c.family,
                input: c.input,
                default: c.default,
                key: c.key,
            })
            .chain(self.values().filter_map(|row| {
                let SupportObject::Class(c) = &row.object else {
                    return None;
                };
                Some(ClassRow {
                    identity: SupportIdentity::declared(
                        row.oid.get(),
                        row.method.0,
                        &c.declaration,
                    ),
                    family: c.family.get(),
                    input: c.input.get(),
                    default: c.is_default,
                    key: c.key.map_or(0, std::num::NonZeroU32::get),
                })
            }))
    }

    pub fn family_operators(&self) -> impl Iterator<Item = FamilyOperator> + '_ {
        super::builtin_operators().chain(self.values().filter_map(|row| {
            let SupportObject::Member(m) = row.object else {
                return None;
            };
            m.operator(row.oid.get(), row.method)
        }))
    }

    pub fn support_procedures(&self) -> impl Iterator<Item = SupportProcedure> + '_ {
        SUPPORT_PROCEDURES
            .iter()
            .copied()
            .chain(AGEIndexFamily::all().flat_map(AGEIndexFamily::procedures))
            .chain(self.values().filter_map(|row| {
                let SupportObject::Member(m) = row.object else {
                    return None;
                };
                m.procedure(row.oid.get())
            }))
    }
}
