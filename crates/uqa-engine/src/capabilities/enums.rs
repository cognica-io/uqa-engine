//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind enum DDL to namespace, identity, publication and transaction visibility state.

use crate::Engine;
use uqa_core::memory::RetainedValue;
use uqa_execution::catalog::enum_type::{EnumRegistry, EnumRegistryPublication, EnumRegistryRead};
use uqa_execution::schema::enums::{EnumLabelVisibility, EnumTypeContext};
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::expr::enums::{EnumLabelCatalog, EnumTypeLabels};
use uqa_sql::schema::domains::removal::TypeObjectBinding;
use uqa_sql::SQLError;

impl Engine {
    pub(crate) fn enum_type_context(&self) -> EnumTypeContext<'_> {
        EnumTypeContext {
            shells: self.shell_completion_context(),
            creation: self.relation_creation_context(),
            identities: self.catalog_identity_reservation_context(),
            writer: self,
            binding: TypeObjectBinding {
                catalog: self,
                authority: self,
                session: self,
            },
            ranges: self,
            allocate_identity: || {
                crate::new_nonzero_catalog_identity("enum", "object identity")
                    .map_err(|error| SQLError::Internal(error.to_string()))
            },
            publication: self,
            domains: self,
            composites: self,
            changes: self,
            visibility: self,
            notices: self,
        }
    }
}

impl Engine {
    /// Enum definitions restore before domains and relations, whose declared types can refer to them.
    pub(crate) fn restore_enums_from_catalog(
        &self,
        catalog: &dyn uqa_storage::CatalogFacade,
    ) -> uqa_storage::StorageBackendResult<()> {
        let registry =
            uqa_execution::catalog::enum_type::restore(catalog, &self.durable.roles.read())?;
        *self.durable.enums.write() = registry;
        Ok(())
    }
}

impl Engine {
    /// The enum registry generation of the running statement: the pinned query snapshot when one exists, otherwise the session's current definitions.
    pub(crate) fn enum_registry_snapshot(&self) -> RetainedValue<EnumRegistry> {
        self.query_catalog_snapshot.as_ref().map_or_else(
            || self.durable.enums.snapshot(),
            |snapshot| snapshot.enums.clone(),
        )
    }
}

impl Engine {
    /// Replace the enum values of a query result by their current labels, as `PostgreSQL` clients receive them from the type's output function. Declared column types keep the enum type.
    ///
    /// # Errors
    ///
    /// Returns an error when a result value names an enum type or label that this session's catalog no longer contains.
    pub fn render_enum_labels(&self, result: &mut uqa_sql::SQLResult) -> Result<(), SQLError> {
        uqa_sql::result::render_result_enum_labels(Some(self), result)
    }
}

impl EnumLabelCatalog for Engine {
    fn value_collations(
        &self,
    ) -> Option<RetainedValue<uqa_sql::catalog::collations::registry::CollationDefinitions>> {
        Some(
            self.catalog_read_view()
                .snapshot()
                .definitions
                .collation_definitions
                .clone(),
        )
    }

    fn compare_range_bounds(
        &self,
        range_oid: u32,
        left: &uqa_core::Value,
        right: &uqa_core::Value,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering, SQLError> {
        uqa_execution::catalog::range_type::support::compare_bounds(
            &self.catalog_read_view(),
            self,
            Some(&self.session.range_comparison_states),
            range_oid,
            (left, right),
            control,
        )
    }

    fn range_bound_equality_key(
        &self,
        range_oid: u32,
        value: &uqa_core::Value,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Vec<u8>>, SQLError> {
        uqa_execution::catalog::range_type::support::bound_equality_key(
            &self.catalog_read_view(),
            self,
            range_oid,
            value,
            control,
        )
    }

    fn value_range_cast_binding(
        &self,
        source: u32,
        target: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ast::FunctionBinding>>, uqa_sql::SQLError>
    {
        self.catalog_read_view()
            .range_cast_binding(source, target, control)
    }

    fn value_range_type(
        &self,
        oid: u32,
    ) -> Result<Option<std::sync::Arc<uqa_sql::expr::RangeValueDescriptor>>, SQLError> {
        self.catalog_read_view().range_value_descriptor(oid)
    }

    fn value_regtype_output(
        &self,
        ty: &uqa_sql::ColumnType,
        oid: i64,
    ) -> Result<Option<String>, SQLError> {
        uqa_sql::expr::EngineValueCatalog(self).value_regtype_output(ty, oid)
    }

    fn value_type_by_oid_with_control(
        &self,
        oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ColumnType>>, SQLError> {
        uqa_sql::expr::EngineHook::resolve_type_oid_with_control(self, oid, control)
    }

    fn value_type_by_oid(&self, oid: u32) -> Result<Option<uqa_sql::ColumnType>, SQLError> {
        uqa_sql::expr::EngineHook::resolve_type_oid(self, oid).map_err(SQLError::Internal)
    }

    fn value_type_exists(&self, oid: u32) -> Result<bool, SQLError> {
        uqa_execution::catalog::projection::type_oid_exists(&self.catalog_execution(), oid)
    }

    fn value_composite_type(
        &self,
        oid: u32,
    ) -> Result<Option<std::sync::Arc<uqa_sql::expr::composites::CompositeTypeDescriptor>>, SQLError>
    {
        uqa_sql::expr::composites::CompositeTypeCatalog::composite_type(self, oid)
    }

    fn value_composite_type_with_control(
        &self,
        oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_sql::expr::composites::OwnedCompositeTypeDescriptor>, SQLError> {
        uqa_sql::expr::composites::CompositeTypeCatalog::composite_type_with_control(
            self, oid, control,
        )
    }

    fn enum_type_comparison_states(
        &self,
    ) -> Option<&uqa_sql::expr::enums::EnumTypeComparisonStates> {
        Some(&self.session.enum_type_comparison_states)
    }

    fn enum_label_position(&self, label_oid: u32) -> Result<Option<(u32, usize)>, SQLError> {
        Ok(self
            .runtime
            .enum_label_cache
            .position(&self.enum_registry_snapshot(), label_oid))
    }

    fn enum_value_by_oid(&self, label_oid: u32) -> Result<Option<uqa_core::EnumValue>, SQLError> {
        Ok(self
            .runtime
            .enum_label_cache
            .value(&self.enum_registry_snapshot(), label_oid))
    }

    fn enum_type_labels(
        &self,
        type_oid: u32,
    ) -> Result<Option<std::sync::Arc<EnumTypeLabels>>, SQLError> {
        Ok(self
            .runtime
            .enum_label_cache
            .labels(&self.enum_registry_snapshot(), type_oid))
    }

    /// Labels added by the outermost transaction to a type it did not create stay unusable until commit.
    fn enum_label_uncommitted(&self, label_oid: u32) -> bool {
        self.session
            .uncommitted_enum_labels
            .lock()
            .is_uncommitted(label_oid)
    }

    /// The regtype spelling of an enum, read from the enum registry alone: label errors are raised while catalog restoration holds transaction state, where building the complete catalog projection must not be attempted.
    fn enum_type_name(&self, type_oid: u32) -> Result<Option<String>, SQLError> {
        let registry = self.enum_registry_snapshot();
        let Some(definition) = registry
            .values()
            .find(|definition| definition.oid == type_oid)
        else {
            return Ok(None);
        };
        let name = uqa_sql::expr::quote_ident(&definition.identity.name);
        let schema = &definition.identity.schema;
        let visible = schema == "pg_catalog"
            || self
                .session
                .state
                .read()
                .search_path
                .iter()
                .any(|entry| entry == schema);
        Ok(Some(if visible {
            name
        } else {
            format!("{}.{name}", uqa_sql::expr::quote_ident(schema))
        }))
    }

    fn has_enum_types(&self) -> bool {
        !self.enum_registry_snapshot().is_empty()
    }
}

impl EnumRegistryPublication for Engine {
    fn enum_registry(&self) -> EnumRegistryRead<'_> {
        Box::new(self.durable.enums.read())
    }
    fn enum_catalog(&self) -> Option<&dyn uqa_storage::CatalogFacade> {
        self.storage.catalog.as_deref()
    }
    fn enum_role_definitions(&self) -> RoleDefinitions {
        self.durable.roles.read().clone()
    }
    fn publish_enum_definitions(&self, registry: EnumRegistry) {
        *self.durable.enums.write() = registry;
    }
}

impl EnumLabelVisibility for Engine {
    fn enum_type_created(&self, type_oid: u32) {
        if !self.session.transactions.lock().is_empty() {
            self.session
                .uncommitted_enum_labels
                .lock()
                .type_created(type_oid);
        }
    }
    fn enum_label_added(&self, type_oid: u32, label_oid: u32) {
        if !self.session.transactions.lock().is_empty() {
            self.session
                .uncommitted_enum_labels
                .lock()
                .label_added(type_oid, label_oid);
        }
    }
}
