//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check event trigger owners and handler signatures against the same restored catalog.

use crate::catalog::{selection_work::inline, CatalogReadView};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{security::authority::AuthorityCatalog, CatalogWork},
    SQLError,
};

pub fn validate(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    inline(with_work(catalog, memory, cancellation, &mut ()))
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    if definitions.event_triggers.is_empty() {
        return Ok(());
    }
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let owners =
        AuthorityCatalog::new_with_work(&definitions.roles, memory, cancellation, work).await?;
    let mut functions = BudgetedMap::new(memory);
    for trigger in definitions.event_triggers.values() {
        owners.checkpoint(work).await?;
        owners.role(trigger.owner)?;
        functions.insert(trigger.function_oid.get(), None)?;
    }
    owners.retire(work).await?;
    super::routine_links::bind(
        &definitions.sql_user_functions,
        &mut functions,
        &control,
        work,
    )
    .await?;
    for (name, trigger) in definitions.event_triggers.iter() {
        control.check()?;
        work.checkpoint().await?;
        let oid = trigger.function_oid.get();
        let target = super::routine_links::target(&functions, oid).ok_or_else(|| {
            SQLError::Internal(format!(
                "event trigger {name} references missing function {oid}"
            ))
        })?;
        if !target
            .is_event_trigger_handler(catalog, &control, work)
            .await?
        {
            return Err(SQLError::Internal(format!(
                "invalid handler function {oid} for event trigger {name}"
            )));
        }
    }
    for _ in functions.into_entries() {
        control.check()?;
        work.checkpoint().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::image_validation::tests::{snapshot, windows_until_rejected};
    use std::num::NonZeroU32;
    use uqa_core::{catalog_role::RoleIdentity, memory::RetainedValue};
    use uqa_sql::catalog::events::{DatabaseEvent, EventTriggerSelection, StoredEventTrigger};

    #[test]
    fn restored_event_triggers_require_the_original_owner_and_a_zero_argument_handler() {
        let replaced = RoleIdentity {
            object_id: [7; 16],
            ..RoleIdentity::BOOTSTRAP
        };
        for (owner, handler, diagnostic) in [
            (replaced, 28_000, "missing or replaced role incarnation"),
            (
                RoleIdentity::BOOTSTRAP,
                28_000,
                "references missing function 28000",
            ),
            (
                RoleIdentity::BOOTSTRAP,
                1397,
                "invalid handler function 1397",
            ),
        ] {
            let mut source = snapshot();
            RetainedValue::make_mut(&mut source.definitions.event_triggers)
                .insert(
                    "watch".into(),
                    StoredEventTrigger {
                        oid: NonZeroU32::new(28_001).unwrap(),
                        owner,
                        function_oid: NonZeroU32::new(handler).unwrap(),
                        enabled: uqa_sql::ast::EventEnableMode::default(),
                        selection: EventTriggerSelection {
                            event: DatabaseEvent::DDLCommandEnd,
                            tags: None,
                        },
                    },
                )
                .unwrap();
            let view = CatalogReadView::new(source);
            let memory = MemoryBudget::new(1 << 20);
            let error = validate(&view, &memory, &CancellationToken::new()).unwrap_err();
            assert!(error.to_string().contains(diagnostic), "{error}");
            assert_eq!(memory.used(), 0);
            windows_until_rejected(&view, 1, diagnostic);
        }
    }
}
