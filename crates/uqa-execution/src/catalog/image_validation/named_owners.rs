//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore-time name uniqueness, namespace existence and role incarnation for owned declarations.

use crate::catalog::{
    namespaces::{namespace_schema_exists_with_work, NamespaceWork},
    selection_work, CatalogReadView,
};
use uqa_core::{
    catalog_role::RoleIdentity,
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
};
use uqa_sql::SQLError;

pub(super) struct NamedOwners<'a> {
    roles: BudgetedMap<RoleIdentity, ()>,
    names: BudgetedMap<(&'a str, &'a str), ()>,
    invalid: fn(&str) -> SQLError,
}

impl<'a> NamedOwners<'a> {
    pub(super) async fn new(
        catalog: &CatalogReadView,
        memory: &MemoryBudget,
        control: &ProductionControl<'_>,
        work: &mut impl selection_work::Work,
        invalid: fn(&str) -> SQLError,
    ) -> Result<Self, SQLError> {
        let mut roles = BudgetedMap::new(memory);
        for role in catalog.snapshot().definitions.roles.values() {
            selection_work::checkpoint(control, work).await?;
            roles.insert(role.identity(), ())?;
        }
        Ok(Self {
            roles,
            names: BudgetedMap::new(memory),
            invalid,
        })
    }

    pub(super) fn name(&mut self, schema: &'a str, name: &'a str) -> Result<(), SQLError> {
        if self.names.insert((schema, name), ())?.is_some() {
            return Err((self.invalid)("name"));
        }
        Ok(())
    }

    pub(super) async fn check_binding(
        &self,
        catalog: &CatalogReadView,
        schema: &str,
        owner: RoleIdentity,
        control: &ProductionControl<'_>,
        work: &mut impl NamespaceWork,
    ) -> Result<(), SQLError> {
        if !namespace_schema_exists_with_work(catalog, "", schema, control, work).await? {
            return Err((self.invalid)("namespace"));
        }
        if !self.roles.contains_key(&owner) {
            return Err((self.invalid)("owner"));
        }
        Ok(())
    }
}
