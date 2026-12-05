//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve and lock the object before invoking its session's label provider.

use super::{set, SecurityLabelCheck, SecurityLabelProviders, SecurityLabelPublication};
use crate::{
    catalog::{context::CatalogContext, object_annotation::ObjectAnnotationContext},
    row_locks::{
        binding::RelationDefinitionSession,
        shared_objects::{CatalogTupleKey, SharedObjectLockSession},
        RelationLockMode,
    },
};
use parking_lot::RwLock;
use uqa_sql::{
    ast::{RoleAttribute, SecurityLabelStmt},
    catalog::security_labels::SecurityLabelKey,
    routines::{declaration::RoutineTypeCatalog, lifecycle::names::RoutineNameCatalog},
    SQLError,
};

pub struct SecurityLabelContext<'a> {
    pub catalog: CatalogContext<'a>,
    pub providers: &'a RwLock<SecurityLabelProviders>,
    pub relations: &'a dyn RelationDefinitionSession,
    pub shared: &'a dyn SharedObjectLockSession,
    pub names: &'a dyn RoutineNameCatalog,
    pub types: &'a dyn RoutineTypeCatalog,
    pub publication: &'a dyn SecurityLabelPublication,
}

pub type SecurityLabelWrite<'a> =
    Box<dyn FnOnce(&SecurityLabelContext<'_>) -> Result<(), SQLError> + 'a>;
pub trait SecurityLabelTransactions {
    fn with_security_label_write(&self, write: SecurityLabelWrite<'_>) -> Result<(), SQLError>;
}

impl SecurityLabelContext<'_> {
    pub fn apply(&self, statement: &SecurityLabelStmt) -> Result<(), SQLError> {
        let (provider, callback) = self
            .providers
            .read()
            .resolve(statement.provider.as_deref())?;
        let lookup = ObjectAnnotationContext {
            catalog: &self.catalog,
            relations: self.relations,
            shared: self.shared,
            names: self.names,
            types: self.types,
            command: crate::catalog::object_annotation::AnnotationCommand::SecurityLabel,
        };
        let object = lookup.lock_target(&statement.target)?;
        let catalog = self.catalog.catalog_read_view();
        let role = object.require_owner(&catalog, &self.catalog.current_role())?;
        if let Some(kind) = object.unsupported_column_kind {
            return Err(SQLError::Diagnostic {
                sqlstate: "42809".into(),
                message: format!("cannot set security label on relation \"{}\"", object.name),
                detail: uqa_sql::catalog::analysis::relkind_not_supported_detail(kind),
                hint: None,
            });
        }
        callback(SecurityLabelCheck {
            object: object.address,
            role: &role.name,
            superuser: role.has(RoleAttribute::Superuser),
            label: statement.label.as_deref(),
        })?;
        let key = SecurityLabelKey {
            object: object.address,
            provider,
        };
        let tuple =
            CatalogTupleKey::security_label(key.catalog_relation(), key.object, &key.provider);
        let mode = if statement.label.is_some() {
            RelationLockMode::Exclusive
        } else {
            RelationLockMode::AccessExclusive
        };
        self.shared
            .acquire_shared_catalog(tuple.lock(), mode)?
            .retain();
        self.shared.refresh_shared_catalog()?;
        self.relations.prepare_definition_write()?;
        set(
            self.publication,
            key,
            statement.label.as_deref(),
            object.persistence,
        )
    }
}
