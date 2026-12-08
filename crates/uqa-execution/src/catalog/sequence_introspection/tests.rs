//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    read_sequence, RelationIdentity, RelationPersistence, RoleCatalogSnapshot, SequenceSecurity,
    SequenceSnapshotSource, SequenceState, StorageBackendResult,
};
use crate::catalog::projection::legacy_sequence_relation_oid;
use crate::catalog::sequence::{
    registry::{SequenceCatalog, SequenceRecord},
    snapshot::SequenceReadSnapshot,
};
use std::cell::{Cell, RefCell};
use uqa_sql::ast::SequenceDataType;
use uqa_sql::catalog::roles::RoleDefinition;
use uqa_sql::catalog::roles::{RoleDefinitions, RoleMemberships};

struct TestCatalog {
    snapshot: RefCell<SequenceReadSnapshot>,
    reads: Cell<usize>,
}

impl SequenceSnapshotSource for TestCatalog {
    fn sequence_read_snapshot(&self) -> StorageBackendResult<SequenceReadSnapshot> {
        self.reads.set(self.reads.get() + 1);
        Ok(self.snapshot.borrow().clone())
    }
}

#[test]
fn sequence_introspection_retains_metadata_and_roles_together_across_complete_removal() {
    let relation = RelationIdentity::from_legacy_name("public.counter").unwrap();
    let object_id = [7; 16];
    let state = SequenceState::initial(1, 1, SequenceDataType::BigInt);
    let roles =
        RoleDefinitions::try_from_iter([("uqa".into(), RoleDefinition::bootstrap())]).unwrap();
    let security = SequenceSecurity {
        role_owner: "uqa".into(),
        acl: None,
    };
    let catalog = TestCatalog {
        snapshot: RefCell::new(SequenceReadSnapshot {
            catalog: uqa_core::memory::RetainedValue::new(
                SequenceCatalog::try_from_iter([(
                    relation.clone(),
                    SequenceRecord {
                        state,
                        object_id,
                        persistence: RelationPersistence::Unlogged,
                        catalog_oid: None,
                    },
                    uqa_sql::catalog::security::BoundSequenceSecurity::bind(&security, &roles)
                        .unwrap(),
                )])
                .unwrap(),
            ),
            roles: RoleCatalogSnapshot {
                database: uqa_core::memory::RetainedValue::new(
                    uqa_sql::catalog::security::database::DatabaseAuthority::bootstrap(),
                ),
                roles: uqa_core::memory::RetainedValue::new(roles),
                memberships: uqa_core::memory::RetainedValue::new(RoleMemberships::new()),
            },
        }),
        reads: Cell::new(0),
    };
    let sequence = read_sequence(&catalog, legacy_sequence_relation_oid(object_id))
        .unwrap()
        .unwrap();
    assert_eq!(catalog.reads.get(), 1);
    {
        let mut current = catalog.snapshot.borrow_mut();
        uqa_core::memory::RetainedValue::make_mut(&mut current.catalog)
            .remove(&relation)
            .unwrap();
        uqa_core::memory::RetainedValue::make_mut(&mut current.roles.roles).clear();
    }
    assert_eq!(sequence.relation, relation);
    assert_eq!(sequence.state, state);
    assert_eq!(sequence.security, security);
    assert_eq!(sequence.persistence, RelationPersistence::Unlogged);
    assert!(sequence.authority.roles.contains_key("uqa"));
    assert!(
        read_sequence(&catalog, legacy_sequence_relation_oid(object_id))
            .unwrap()
            .is_none()
    );
    assert_eq!(catalog.reads.get(), 2);
    assert!(
        read_sequence(&catalog, legacy_sequence_relation_oid([8; 16]))
            .unwrap()
            .is_none()
    );
}
