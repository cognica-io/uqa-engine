//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{error, ExtensionPublication};
use crate::catalog::{context::CatalogContext, projection::resolve_regclass_oid};
use std::{
    num::NonZeroU32,
    sync::atomic::{AtomicU32, Ordering},
};
use uqa_core::Value;
use uqa_sql::{
    catalog::{
        dependencies::{ObjectAddress, RELATION_CLASS},
        extensions::ExtensionConfiguration,
        resolution::strict_regclass_oid,
    },
    SQLError,
};

/// One executing script per database session, shared with nested SQL and
/// deletion walks. Releasing the frame restores the inactive state on all exits.
#[derive(Default)]
pub struct ScriptState(AtomicU32);

pub(super) struct ScriptScope<'a> {
    state: &'a ScriptState,
}

impl ScriptState {
    pub(crate) fn current(&self) -> Option<NonZeroU32> {
        NonZeroU32::new(self.0.load(Ordering::Acquire))
    }
    pub(super) fn enter(&self, oid: NonZeroU32) -> Result<ScriptScope<'_>, SQLError> {
        self.0
            .compare_exchange(0, oid.get(), Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| error("0A000", "nested extension scripts are not allowed"))?;
        Ok(ScriptScope { state: self })
    }
}

impl Drop for ScriptScope<'_> {
    fn drop(&mut self) {
        self.state.0.store(0, Ordering::Release);
    }
}

pub fn configuration_dump(
    catalog: &CatalogContext<'_>,
    registry: &dyn ExtensionPublication,
    function: &str,
    arguments: &[Value],
) -> Result<Value, SQLError> {
    let [relation, condition] = arguments else {
        return Err(SQLError::BadArity {
            name: function.into(),
            expected: "2".into(),
            actual: arguments.len(),
        });
    };
    if matches!(relation, Value::Null) || matches!(condition, Value::Null) {
        return Ok(Value::Null);
    }
    let Some(oid) = strict_regclass_oid(function, std::slice::from_ref(relation), &mut |name| {
        resolve_regclass_oid(catalog, name)
    })?
    else {
        return Ok(Value::Null);
    };
    let Value::Str(condition) = condition else {
        return Err(SQLError::TypeMismatch(format!(
            "{function} requires a text condition"
        )));
    };
    let active = registry.script_state().current().ok_or_else(|| {
        error(
            "0A000",
            "pg_extension_config_dump() can only be called from an SQL script executed by CREATE EXTENSION",
        )
    })?;
    let installed = registry.installed_extensions();
    let (name, row) = installed
        .by_oid(active.get())
        .ok_or_else(|| SQLError::Internal(format!("missing active extension {active}")))?;
    let relation = u32::try_from(oid)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| error("42P01", format!("OID {oid} does not refer to a table")))?;
    let address = ObjectAddress::whole(RELATION_CLASS, relation.get());
    if row.members.binary_search(&address).is_err() {
        let object = crate::schema::deletion::catalog_dependencies(catalog)?
            .describe(catalog, address)?
            .ok_or_else(|| error("42P01", format!("OID {oid} does not refer to a table")))?;
        return Err(error(
            "55000",
            format!("{object} is not a member of the extension being created"),
        ));
    }
    let mut changed = row.clone();
    if let Some(entry) = changed
        .configuration
        .iter_mut()
        .find(|entry| entry.relation == relation)
    {
        entry.condition.clone_from(condition);
    } else {
        changed.configuration.push(ExtensionConfiguration {
            relation,
            condition: condition.clone(),
        });
    }
    registry.change(name, Some(changed))?;
    Ok(Value::Void)
}

/// Existing-object decisions are made after ordinary resolution selected an
/// identity. Only an active installation or update needs this additional owner.
pub struct ScriptObjects<'a> {
    catalog: CatalogContext<'a>,
    registry: &'a dyn ExtensionPublication,
    extension: NonZeroU32,
}

impl<'a> ScriptObjects<'a> {
    pub fn active(
        registry: &'a dyn ExtensionPublication,
        catalog: impl FnOnce() -> CatalogContext<'a>,
    ) -> Option<Self> {
        let extension = registry.script_state().current()?;
        Some(Self {
            catalog: catalog(),
            registry,
            extension,
        })
    }

    fn require(&self, object: ObjectAddress, detail: &str) -> Result<(), SQLError> {
        let installed = self.registry.installed_extensions();
        let (name, row) = installed.by_oid(self.extension.get()).ok_or_else(|| {
            SQLError::Internal(format!("missing active extension {}", self.extension))
        })?;
        if row.members.binary_search(&object).is_ok() {
            return Ok(());
        }
        let dependencies = crate::schema::deletion::catalog_dependencies(&self.catalog)?;
        let description = dependencies
            .describe(&self.catalog, object)?
            .ok_or_else(|| SQLError::Internal(format!("missing extension target {object:?}")))?;
        Err(SQLError::Diagnostic {
            sqlstate: "55000".into(),
            message: format!("{description} is not a member of extension \"{name}\""),
            detail: Some(detail.into()),
            hint: None,
        })
    }

    pub(crate) fn skip_existing(&self, object: ObjectAddress) -> Result<(), SQLError> {
        self.require(
            object,
            "An extension may only use CREATE ... IF NOT EXISTS to skip object creation if the conflicting object is one that it already owns.",
        )
    }

    pub(crate) fn replace(&self, object: ObjectAddress) -> Result<(), SQLError> {
        self.require(
            object,
            "An extension is not allowed to replace an object that it does not own.",
        )
    }

    pub(crate) fn skip_relation(&self, bound: &str) -> Result<(), SQLError> {
        let oid = crate::catalog::projection::resolve_bound_regclass_oid(&self.catalog, bound)?
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| SQLError::UnknownTable(bound.into()))?;
        self.skip_existing(ObjectAddress::whole(RELATION_CLASS, oid))
    }
}
