//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{DependencyBuilder, MemberObject};
use uqa_sql::catalog::{
    dependencies::{
        DependencyKind, ObjectAddress, SharedDependencyKind, POLICY_CLASS, RELATION_CLASS,
    },
    row_security::PolicyRoles,
};

impl DependencyBuilder<'_> {
    pub(super) fn record_policies(&mut self, database: u32) {
        for table in self.catalog.snapshot().tables.values() {
            let relation = table.catalog_oids.relation;
            for policy in &table.row_security.policies {
                let address = ObjectAddress::whole(POLICY_CLASS, policy.oid);
                self.objects.add_member(
                    POLICY_CLASS,
                    policy.oid,
                    MemberObject::Policy {
                        name: policy.name.clone(),
                        relation,
                    },
                );
                self.recorder.record(
                    address,
                    ObjectAddress::whole(RELATION_CLASS, relation),
                    DependencyKind::Auto,
                );
                for predicate in [policy.using.as_deref(), policy.with_check.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    for &dependency in &predicate.dependencies {
                        self.recorder
                            .record(address, dependency, DependencyKind::Normal);
                    }
                }
                if let PolicyRoles::Roles(roles) = &policy.roles {
                    for role in roles {
                        self.record_role(database, address, role.oid, SharedDependencyKind::Policy);
                    }
                }
            }
        }
    }
}
