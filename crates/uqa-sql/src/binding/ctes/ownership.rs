//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lexical shadowing moves prior entries with their exact nodes and restores them without allocating.

use super::super::{
    production::{BindingMap, BindingNameSet},
    RowSchema, SchemaScope,
};
use crate::{plan::CTEPlan, SQLError};
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl, ProductionVec};

pub(in crate::binding) struct CTEScopeEntry {
    name: Produced<String>,
    schemas: BindingMap<RowSchema>,
    non_returning: BindingNameSet,
}

pub(in crate::binding) struct CTEScopeStack {
    entries: Vec<CTEScopeEntry>,
    _memory: Option<MemoryReservation>,
}

impl CTEScopeStack {
    pub(in crate::binding) fn new(
        capacity: usize,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut entries = ProductionVec::new(*control);
        entries.reserve(capacity)?;
        let (entries, memory) = entries.finish()?.into_parts();
        Ok(Self {
            entries,
            _memory: memory,
        })
    }

    pub(in crate::binding) fn push(&mut self, entry: CTEScopeEntry) {
        assert!(
            self.entries.len() < self.entries.capacity(),
            "CTE scope capacity was admitted before publication"
        );
        self.entries.push(entry);
    }
}

pub(in crate::binding) struct InstalledCTEs<'a> {
    pub(in crate::binding) scope: &'a mut SchemaScope,
    previous: Option<CTEScopeStack>,
}

impl<'a> InstalledCTEs<'a> {
    pub(in crate::binding) fn new(
        scope: &'a mut SchemaScope,
        capacity: usize,
    ) -> Result<Self, SQLError> {
        let previous = CTEScopeStack::new(capacity, &scope.control())?;
        Ok(Self {
            scope,
            previous: Some(previous),
        })
    }

    pub(in crate::binding) fn install(
        &mut self,
        cte: &CTEPlan,
        schema: RowSchema,
    ) -> Result<(), SQLError> {
        let entry = self.scope.install_cte_schema(cte, Some(schema))?;
        self.previous
            .as_mut()
            .expect("active CTE scope")
            .push(entry);
        Ok(())
    }

    /// Transfer restoration to a query that has finished installing its CTEs.
    pub(in crate::binding) fn into_previous(mut self) -> CTEScopeStack {
        self.previous.take().expect("active CTE scope")
    }
}

impl Drop for InstalledCTEs<'_> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            self.scope.restore_owned_cte_schemas(previous);
        }
    }
}

impl SchemaScope {
    pub(in crate::binding) fn install_cte_schema(
        &mut self,
        cte: &CTEPlan,
        schema: Option<RowSchema>,
    ) -> Result<CTEScopeEntry, SQLError> {
        let control = self.control();
        control.check()?;
        let name = control.copy_text(&cte.name)?;
        let mut schemas = BindingMap::new();
        if let Some(schema) = schema {
            schemas.insert_with_control(&cte.name, schema, &control)?;
        }
        let mut non_returning = BindingNameSet::new();
        if !cte.body.returns_rows() {
            non_returning.insert_with_control(&cte.name, &control)?;
        }
        control.check()?;
        let previous = CTEScopeEntry {
            name,
            schemas: self.ctes.extract(&cte.name),
            non_returning: self.non_returning_ctes.extract(&cte.name),
        };
        self.ctes.append(schemas);
        self.non_returning_ctes.append(non_returning);
        Ok(previous)
    }

    pub(in crate::binding) fn set_cte_schema(
        &mut self,
        name: &str,
        schema: RowSchema,
    ) -> Result<(), SQLError> {
        let owner = self.control().capture();
        self.ctes
            .insert_with_control(name, schema, &owner.control())?;
        Ok(())
    }

    pub(super) fn restore_owned_cte_schemas(&mut self, mut previous: CTEScopeStack) {
        while let Some(entry) = previous.entries.pop() {
            self.ctes.remove(&entry.name);
            self.non_returning_ctes.remove(&entry.name);
            self.ctes.append(entry.schemas);
            self.non_returning_ctes.append(entry.non_returning);
        }
    }
}
