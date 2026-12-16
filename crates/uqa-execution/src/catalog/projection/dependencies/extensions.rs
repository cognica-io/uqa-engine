//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependency rows for members of installed extensions.

use super::DependencyBuilder;
use uqa_sql::catalog::dependencies::{DependencyKind, ObjectAddress, EXTENSION_CLASS};

impl DependencyBuilder<'_> {
    pub(super) fn record_bundled_extensions(&mut self) {
        for (installed, _) in self.catalog.snapshot().definitions.packages.bootstrap() {
            let extension = ObjectAddress::whole(EXTENSION_CLASS, installed.oid);
            for &member in installed.members {
                self.recorder
                    .record(member, extension, DependencyKind::Extension);
            }
        }
    }
}
