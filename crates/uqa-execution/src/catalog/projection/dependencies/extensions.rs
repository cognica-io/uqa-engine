//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependency rows for members of installed extensions.

use super::DependencyBuilder;
use uqa_sql::catalog::dependencies::{DependencyKind, ObjectAddress, EXTENSION_CLASS};

impl DependencyBuilder<'_> {
    pub(super) fn record_extensions(&mut self) {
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
    }
}

use super::{CatalogDependencies, CatalogObject, RelationKind};
use std::collections::BTreeSet;
use uqa_sql::catalog::dependencies::{RELATION_CLASS, TYPE_CLASS};

impl CatalogDependencies {
    /// Directly created objects and the types `PostgreSQL` attaches to them.
    /// Indexes, column defaults, constraints and rewrite rules retain their
    /// internal dependency on their parent instead of a second extension edge.
    pub(crate) fn extension_objects(&self) -> BTreeSet<ObjectAddress> {
        self.objects
            .unpinned
            .iter()
            .filter_map(|&(class, oid)| {
                let address = ObjectAddress::whole(class, oid);
                let eligible = match self.catalog_object(address)? {
                    CatalogObject::Relation { kind, .. } => {
                        !matches!(kind, RelationKind::Index | RelationKind::CompositeType)
                    }
                    CatalogObject::Type(_)
                    | CatalogObject::ArrayType { .. }
                    | CatalogObject::RowType { .. }
                    | CatalogObject::Routine { .. }
                    | CatalogObject::Schema(_)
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

    pub(crate) fn extension_family(&self, object: ObjectAddress) -> BTreeSet<ObjectAddress> {
        let mut family = BTreeSet::from([object]);
        let candidates = self.extension_objects();
        loop {
            let count = family.len();
            for &address in &candidates {
                let parent = match self.catalog_object(address) {
                    Some(CatalogObject::RowType { relation }) => {
                        ObjectAddress::whole(RELATION_CLASS, relation)
                    }
                    Some(CatalogObject::ArrayType { element }) => {
                        ObjectAddress::whole(TYPE_CLASS, element)
                    }
                    _ => continue,
                };
                if family.contains(&parent) {
                    family.insert(address);
                }
            }
            if family.len() == count {
                return family;
            }
        }
    }
}
