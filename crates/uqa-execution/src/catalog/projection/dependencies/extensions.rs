//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependency rows for members of installed extensions.

use super::{CatalogObjects, DependencyBuilder};
use std::collections::BTreeMap;
use uqa_sql::catalog::dependencies::{DependencyKind, ObjectAddress, EXTENSION_CLASS};
use uqa_sql::{
    catalog::{extensions::StoredExtension, security::default_acl::Entries},
    SQLError,
};

impl DependencyBuilder<'_> {
    pub(super) fn record_extensions(&mut self) -> Result<(), SQLError> {
        for (key, row) in self.catalog.snapshot().definitions.model_instances.iter() {
            let (namespace, _) = uqa_sql::catalog::extensions::StoredModelInstance::split_key(key)
                .ok_or_else(|| SQLError::Internal("invalid model instance name".into()))?;
            let instance = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::MODEL_INSTANCE_CLASS,
                row.oid.get(),
            );
            let schema = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::NAMESPACE_CLASS,
                namespace.get(),
            );
            if self.objects.is_unpinned(schema) {
                self.recorder
                    .record(instance, schema, DependencyKind::Normal);
            }
            self.recorder.record(
                instance,
                ObjectAddress::whole(EXTENSION_CLASS, row.extension.get()),
                DependencyKind::Normal,
            );
        }
        for record in self
            .catalog
            .snapshot()
            .definitions
            .installed_extensions
            .values()
        {
            let extension = ObjectAddress::whole(EXTENSION_CLASS, record.oid.get());
            let namespace = ObjectAddress::whole(
                uqa_sql::catalog::dependencies::NAMESPACE_CLASS,
                record.namespace.get(),
            );
            if self.objects.is_unpinned(namespace) {
                self.recorder
                    .record(extension, namespace, DependencyKind::Normal);
            }
            for prerequisite in &record.prerequisites {
                self.recorder.record(
                    extension,
                    ObjectAddress::whole(EXTENSION_CLASS, prerequisite.get()),
                    DependencyKind::Normal,
                );
            }
            for &member in &record.members {
                self.recorder
                    .record(member, extension, DependencyKind::Extension);
            }
        }
        for (installed, _) in self.catalog.snapshot().definitions.packages.bootstrap() {
            let extension = ObjectAddress::whole(EXTENSION_CLASS, installed.oid);
            for &member in installed.members {
                self.recorder
                    .record(member, extension, DependencyKind::Extension);
            }
        }
        Ok(())
    }
}

use super::{CatalogDependencies, CatalogObject, RelationKind};
use std::collections::BTreeSet;
use uqa_sql::catalog::dependencies::TYPE_CLASS;

impl CatalogObjects {
    /// Directly created objects and the types `PostgreSQL` attaches to them.
    /// Indexes, column defaults, constraints and rewrite rules retain their
    /// internal dependency on their parent instead of a second extension edge.
    pub(crate) fn extension_objects(&self) -> BTreeSet<ObjectAddress> {
        self.unpinned
            .iter()
            .filter_map(|&(class, oid)| {
                let address = ObjectAddress::whole(class, oid);
                let eligible = match self.catalog_object(address)? {
                    CatalogObject::Relation { kind, .. } => {
                        !matches!(kind, RelationKind::Index | RelationKind::CompositeType)
                    }
                    CatalogObject::IndexSupport(object) => matches!(
                        object.class_id,
                        uqa_sql::catalog::dependencies::OPCLASS_CLASS
                            | uqa_sql::catalog::dependencies::OPFAMILY_CLASS
                    ),
                    CatalogObject::Type(_)
                    | CatalogObject::RangeCast
                    | CatalogObject::ArrayType { .. }
                    | CatalogObject::RowType { .. }
                    | CatalogObject::Routine { .. }
                    | CatalogObject::Schema(_)
                    | CatalogObject::Operator(_)
                    | CatalogObject::Cast(_)
                    | CatalogObject::Transform(_)
                    | CatalogObject::TextSearch(_)
                    | CatalogObject::Collation(_)
                    | CatalogObject::EventTrigger { .. }
                    | CatalogObject::ForeignServer { .. }
                    | CatalogObject::ForeignWrapper { .. } => true,
                    _ => false,
                };
                eligible.then_some(address)
            })
            .collect()
    }
}

impl CatalogDependencies {
    pub(crate) fn extension_objects(&self) -> BTreeSet<ObjectAddress> {
        self.objects.extension_objects()
    }

    pub(crate) fn extension_family(&self, object: ObjectAddress) -> BTreeSet<ObjectAddress> {
        let mut family = BTreeSet::from([object]);
        let mut pending = vec![object];
        while let Some(parent) = pending.pop() {
            for edge in self.graph().dependents_of(parent) {
                if edge.kind == DependencyKind::Internal
                    && edge.dependent.class_id == TYPE_CLASS
                    && family.insert(edge.dependent)
                {
                    pending.push(edge.dependent);
                }
            }
        }
        family
    }
}

#[derive(Default)]
pub(super) struct Privileges {
    pub(super) entries: BTreeMap<ObjectAddress, Entries>,
    pub(super) owners: BTreeMap<ObjectAddress, uqa_core::catalog_role::RoleIdentity>,
}

/// The shared dependency walk supplies the current grants with their original
/// role identities. A script needs no reconstruction of expression dependencies.
pub(crate) struct ExtensionSnapshot {
    privileges: Privileges,
}

impl ExtensionSnapshot {
    pub(crate) fn members(
        context: &crate::catalog::context::CatalogContext<'_>,
    ) -> Result<BTreeSet<ObjectAddress>, SQLError> {
        let (catalog, resolution) = crate::schema::deletion::dependency_inputs(context)?;
        Ok(DependencyBuilder::new(context, &catalog, &resolution)?
            .objects
            .extension_objects())
    }

    pub(crate) fn capture(
        context: &crate::catalog::context::CatalogContext<'_>,
    ) -> Result<Self, SQLError> {
        let (catalog, resolution) = crate::schema::deletion::dependency_inputs(context)?;
        let mut builder = DependencyBuilder::new(context, &catalog, &resolution)?;
        Self::from_builder(&mut builder)
    }

    fn from_builder(builder: &mut DependencyBuilder<'_>) -> Result<Self, SQLError> {
        builder.captured_acls = Some(Privileges::default());
        builder.record_shared()?;
        Ok(Self {
            privileges: builder
                .captured_acls
                .take()
                .expect("extension privilege capture"),
        })
    }

    pub(crate) fn publish_grants(
        context: &crate::catalog::context::CatalogContext<'_>,
        targets: &crate::catalog::extensions::privileges::GrantTargets,
        registry: &dyn crate::catalog::extensions::ExtensionPublication,
        locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    ) -> Result<(), SQLError> {
        let (catalog, resolution) = crate::schema::deletion::dependency_inputs(context)?;
        let mut builder = DependencyBuilder::new(context, &catalog, &resolution)?;
        let mut keys = targets.objects.clone();
        for (identity, column) in &targets.relations {
            let address = builder
                .objects
                .relation_address(identity, column.as_deref())
                .ok_or_else(|| SQLError::Internal("missing relation grant target".into()))?;
            keys.insert(address);
        }
        Self::from_builder(&mut builder)?.record_privileges(registry, locks, &keys)
    }

    pub(crate) fn remove_role_grants(
        &self,
        object: ObjectAddress,
        entries: &mut Entries,
        roles: &BTreeSet<uqa_core::catalog_role::RoleIdentity>,
    ) -> Result<(), SQLError> {
        let owner = self
            .privileges
            .owners
            .get(&object.whole_object())
            .ok_or_else(|| SQLError::Internal("missing owner of initial privileges".into()))?;
        uqa_sql::catalog::security::drop_owned::initial_privileges(*owner, entries, roles)?;
        Ok(())
    }

    pub(crate) fn attach(
        &self,
        row: &mut StoredExtension,
        family: &BTreeSet<ObjectAddress>,
        registry: &dyn crate::catalog::extensions::ExtensionPublication,
        locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    ) -> Result<(), SQLError> {
        row.members.extend(family);
        row.members.sort_unstable();
        let keys = self
            .privileges
            .entries
            .keys()
            .copied()
            .filter(|object| family.contains(&object.whole_object()))
            .collect();
        self.record_privileges(registry, locks, &keys)
    }

    pub(crate) fn record_privileges(
        &self,
        registry: &dyn crate::catalog::extensions::ExtensionPublication,
        locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
        keys: &BTreeSet<ObjectAddress>,
    ) -> Result<(), SQLError> {
        crate::catalog::extensions::privileges::change(registry, locks, keys, |key, _| {
            Ok(self.privileges.entries.get(&key).cloned())
        })
    }

    pub(crate) fn apply(
        after: &BTreeSet<ObjectAddress>,
        before: &BTreeSet<ObjectAddress>,
        row: &mut StoredExtension,
    ) -> bool {
        if after == before {
            return false;
        }
        row.members.retain(|object| after.contains(object));
        row.members.extend(after.difference(before).copied());
        row.members.sort_unstable();
        true
    }
}
