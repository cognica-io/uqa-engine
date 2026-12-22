//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Target binding and lock waits preserve relation identity and hierarchy lifetime.

use super::*;
use crate::row_locks::{RowLockManager, ScopedRelationLock};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
};

#[derive(Default)]
struct Fixture {
    tables: RefCell<Vec<AnalyzeTarget>>,
    changes: RefCell<VecDeque<Option<Vec<AnalyzeTarget>>>>,
    children: RefCell<Vec<AnalyzeTarget>>,
    parents: std::collections::BTreeMap<String, Vec<String>>,
    descendant_changes: RefCell<VecDeque<Vec<AnalyzeTarget>>>,
    acquired: RefCell<Vec<(String, RelationLockMode)>>,
    notices: RefCell<Vec<uqa_sql::SQLNotice>>,
    authorized: RefCell<Vec<String>>,
    manager: RowLockManager,
    denied: Cell<bool>,
}

fn target(name: &str, object: u8) -> AnalyzeTarget {
    AnalyzeTarget {
        name: name.into(),
        object_id: [object; 16],
        partitioned: false,
    }
}

impl Fixture {
    fn context(&self) -> AnalyzeContext<'_> {
        AnalyzeContext {
            catalog: self,
            locks: self,
            notices: self,
            privileges: Some(self),
        }
    }
}

impl AnalyzeCatalog for Fixture {
    fn resolve(
        &self,
        name: &str,
        _: RelationLookupMode,
    ) -> Result<Option<AnalyzeTarget>, SQLError> {
        Ok(self
            .tables
            .borrow()
            .iter()
            .find(|table| table.name == name)
            .cloned())
    }
    fn all_tables(&self) -> Vec<AnalyzeTarget> {
        self.tables.borrow().clone()
    }
    fn current_target(&self, object_id: [u8; 16]) -> Option<AnalyzeTarget> {
        self.tables
            .borrow()
            .iter()
            .find(|table| table.object_id == object_id)
            .cloned()
    }
    fn inheritance_parents(&self, relation: &uqa_core::RelationIdentity) -> Vec<String> {
        self.parents
            .get(&relation.name)
            .cloned()
            .unwrap_or_default()
    }
    fn descendants(&self, _name: &str) -> Result<Vec<AnalyzeTarget>, SQLError> {
        if let Some(next) = self.descendant_changes.borrow_mut().pop_front() {
            *self.children.borrow_mut() = next;
        }
        Ok(self.children.borrow().clone())
    }
}

impl RelationLockSession for Fixture {
    fn acquire(
        &self,
        name: &str,
        mode: RelationLockMode,
        _nowait: bool,
    ) -> Result<Option<ScopedRelationLock<'_>>, SQLError> {
        self.acquired.borrow_mut().push((name.into(), mode));
        self.manager
            .acquire_scoped_relation(
                1,
                self.manager.table_key(name),
                mode,
                (0, 1),
                &uqa_core::CancellationToken::new(),
            )
            .map(Some)
    }
    fn refresh_after_wait(&self) -> Result<(), SQLError> {
        if let Some(Some(tables)) = self.changes.borrow_mut().pop_front() {
            *self.tables.borrow_mut() = tables;
        }
        Ok(())
    }
}

impl AnalyzeNotices for Fixture {
    fn notice(&self, notice: uqa_sql::SQLNotice) {
        self.notices.borrow_mut().push(notice);
    }
}

impl VacuumPrivileges for Fixture {
    fn permits_maintenance(
        &self,
        table: &str,
        command: MaintenanceCommand,
    ) -> Result<bool, SQLError> {
        if self.denied.get() {
            self.notice(command.permission_warning(table));
            return Ok(false);
        }
        self.authorized.borrow_mut().push(table.into());
        Ok(true)
    }
}

#[test]
fn initial_name_binding_follows_replacement_before_the_object_is_selected() {
    let fixture = Fixture::default();
    *fixture.tables.borrow_mut() = vec![target("t", 1)];
    fixture
        .changes
        .borrow_mut()
        .push_back(Some(vec![target("t", 2)]));
    let selected = prepare_targets(&fixture.context(), Some("t")).unwrap();
    assert_eq!(selected, vec![target("t", 2)]);
    assert_eq!(
        *fixture.acquired.borrow(),
        vec![
            ("t".into(), RelationLockMode::AccessShare),
            ("t".into(), RelationLockMode::AccessShare),
            ("t".into(), RelationLockMode::ShareUpdateExclusive),
        ]
    );
    assert_eq!(*fixture.authorized.borrow(), ["t"]);
}

#[test]
fn an_object_renamed_after_binding_is_locked_again_under_its_current_name() {
    let fixture = Fixture::default();
    *fixture.tables.borrow_mut() = vec![target("old", 1)];
    fixture
        .changes
        .borrow_mut()
        .extend([None, Some(vec![target("new", 1)])]);
    let selected = prepare_targets(&fixture.context(), Some("old")).unwrap();
    assert_eq!(selected, vec![target("new", 1)]);
    assert_eq!(
        fixture.acquired.borrow().last().unwrap(),
        &("new".into(), RelationLockMode::ShareUpdateExclusive)
    );
    let mut analyzed = Vec::new();
    run_locked_targets(&selected, |name| {
        analyzed.push(name.to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(analyzed, ["new"]);
    assert_eq!(*fixture.authorized.borrow(), ["new"]);
    assert!(fixture
        .manager
        .try_acquire_relation(
            2,
            fixture.manager.table_key("old"),
            RelationLockMode::AccessExclusive,
            0,
            &uqa_core::CancellationToken::new(),
        )
        .unwrap());
    assert!(!fixture
        .manager
        .try_acquire_relation(
            2,
            fixture.manager.table_key("new"),
            RelationLockMode::AccessExclusive,
            0,
            &uqa_core::CancellationToken::new(),
        )
        .unwrap());
}

#[test]
fn dropping_a_renamed_target_reports_the_requested_relation_and_releases_its_locks() {
    let fixture = Fixture::default();
    *fixture.tables.borrow_mut() = vec![target("original", 1)];
    fixture
        .changes
        .borrow_mut()
        .extend([None, Some(vec![target("renamed", 1)]), Some(Vec::new())]);
    assert!(prepare_requested_target(&fixture.context(), "original")
        .unwrap()
        .is_none());
    assert_eq!(
        *fixture.notices.borrow(),
        [uqa_sql::SQLNotice::warning(
            "skipping analyze of \"original\" --- relation no longer exists"
        )
        .with_sqlstate("42P01")]
    );
    for spelling in ["original", "renamed"] {
        assert!(fixture
            .manager
            .try_acquire_relation(
                2,
                fixture.manager.table_key(spelling),
                RelationLockMode::AccessExclusive,
                0,
                &uqa_core::CancellationToken::new()
            )
            .unwrap());
    }
}

#[test]
fn replacement_after_binding_is_skipped_instead_of_analyzing_the_new_object() {
    let fixture = Fixture::default();
    *fixture.tables.borrow_mut() = vec![target("t", 1)];
    fixture
        .changes
        .borrow_mut()
        .extend([None, Some(vec![target("t", 2)])]);
    let selected = prepare_targets(&fixture.context(), Some("t")).unwrap();
    assert_eq!(selected.len(), 0);
    run_locked_targets(&selected, |_| panic!("a replacement must not be analyzed")).unwrap();
    assert_eq!(
        *fixture.notices.borrow(),
        [
            uqa_sql::SQLNotice::warning("skipping analyze of \"t\" --- relation no longer exists")
                .with_sqlstate("42P01")
        ]
    );
    assert!(fixture.authorized.borrow().is_empty());
}

#[test]
fn hierarchy_sources_take_access_share_while_only_the_statistics_target_takes_exclusive_analysis() {
    let fixture = Fixture {
        children: RefCell::new(vec![target("parent", 1), target("child", 2)]),
        ..Fixture::default()
    };
    *fixture.tables.borrow_mut() = vec![target("parent", 1), target("child", 2)];
    let selected = prepare_targets(&fixture.context(), Some("parent")).unwrap();
    assert_eq!(selected, vec![target("parent", 1)]);
    assert_eq!(
        *fixture.acquired.borrow(),
        vec![
            ("parent".into(), RelationLockMode::AccessShare),
            ("parent".into(), RelationLockMode::ShareUpdateExclusive),
            ("child".into(), RelationLockMode::AccessShare),
        ]
    );
}

#[test]
fn renamed_descendant_between_enumeration_and_lookup_is_locked_under_current_name() {
    let fixture = Fixture::default();
    // The same object has a new name when the first child lock is acquired.
    *fixture.tables.borrow_mut() = vec![target("parent", 1), target("child_new", 2)];
    fixture.descendant_changes.borrow_mut().extend([
        vec![target("parent", 1), target("child_old", 2)],
        vec![target("parent", 1), target("child_new", 2)],
    ]);
    let selected = prepare_targets(&fixture.context(), Some("parent")).unwrap();
    assert_eq!(selected, vec![target("parent", 1)]);
    assert_eq!(
        *fixture.acquired.borrow(),
        vec![
            ("parent".into(), RelationLockMode::AccessShare),
            ("parent".into(), RelationLockMode::ShareUpdateExclusive),
            ("child_old".into(), RelationLockMode::AccessShare),
            ("child_new".into(), RelationLockMode::AccessShare),
        ]
    );
}

#[test]
fn missing_targets_error_and_revoked_maintenance_privileges_warn_after_the_wait() {
    let fixture = Fixture::default();
    assert_eq!(
        prepare_targets(&fixture.context(), Some("t"))
            .unwrap_err()
            .sqlstate(),
        Some("42P01")
    );
    assert!(prepare_optional_target(&fixture.context(), "t")
        .unwrap()
        .is_none());
    *fixture.tables.borrow_mut() = vec![target("t", 1)];
    fixture.denied.set(true);
    assert!(prepare_targets(&fixture.context(), Some("t"))
        .unwrap()
        .is_empty());
    assert_eq!(
        *fixture.notices.borrow(),
        [uqa_sql::SQLNotice::warning(
            "permission denied to analyze \"t\", skipping it"
        )]
    );
    assert_eq!(
        fixture.acquired.borrow().last().unwrap().1,
        RelationLockMode::ShareUpdateExclusive
    );
}

#[test]
fn a_denied_root_keeps_its_descendants_and_a_replaced_descendant_is_skipped_silently() {
    let fixture = Fixture::default();
    *fixture.tables.borrow_mut() = vec![target("parent", 1), target("child", 2)];
    *fixture.children.borrow_mut() = vec![target("parent", 1), target("child", 2)];
    fixture.denied.set(true);
    let mut selected = select_named_targets(
        &fixture.context(),
        "parent",
        true,
        MaintenanceCommand::Analyze,
    )
    .unwrap();
    assert_eq!(
        selected,
        [SelectedAnalyzeTarget::Discovered(target("child", 2))]
    );
    assert_eq!(fixture.notices.borrow().len(), 1);
    fixture.denied.set(false);
    *fixture.tables.borrow_mut() = vec![target("parent", 1), target("child", 3)];
    assert!(admit_target(
        &fixture.context(),
        selected.pop().unwrap(),
        MaintenanceCommand::Analyze,
        RelationLockMode::ShareUpdateExclusive
    )
    .unwrap()
    .is_none());
    assert_eq!(fixture.notices.borrow().len(), 1);
}

#[test]
fn inherited_sampling_retains_its_source_order_while_locks_follow_all_parent_paths() {
    let source = vec![
        target("root", 1),
        target("middle", 2),
        target("a_leaf", 3),
        target("z_other", 4),
        target("a_leaf", 3),
    ];
    let fixture = Fixture {
        tables: RefCell::new(source.clone()),
        children: RefCell::new(source),
        parents: std::collections::BTreeMap::from([
            ("a_leaf".into(), vec!["middle".into(), "z_other".into()]),
            ("middle".into(), vec!["root".into()]),
            ("z_other".into(), vec!["root".into()]),
        ]),
        ..Fixture::default()
    };
    let members = lock_descendants(&fixture.context(), "root").unwrap();
    assert_eq!(members, ["root", "middle", "a_leaf", "z_other", "a_leaf"]);
    assert_eq!(
        *fixture.acquired.borrow(),
        ["middle", "z_other", "a_leaf"].map(|name| (name.into(), RelationLockMode::AccessShare))
    );
}
