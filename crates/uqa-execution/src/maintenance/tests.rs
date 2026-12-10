//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::cell::{Cell, RefCell};
use uqa_sql::ast::{VacuumOption, VacuumTarget};
use uqa_storage::{StorageBackendResult, StoredDocument};

#[derive(Default)]
struct Fixture {
    calls: RefCell<Vec<&'static str>>,
    depth: Cell<usize>,
    denied: Cell<bool>,
    failure: RefCell<Option<StorageBackendError>>,
}

impl Fixture {
    fn context(&self) -> VacuumContext<'_> {
        VacuumContext {
            relations: self,
            storage: self,
            rows: self,
            maintenance: self,
            transactions: self,
        }
    }
    fn operation(&self, name: &'static str) -> StorageBackendResult<()> {
        self.calls.borrow_mut().push(name);
        self.failure.borrow_mut().take().map_or(Ok(()), Err)
    }
}
impl VacuumRelations for Fixture {
    fn require_table(&self, _: &str) -> Result<Box<dyn VacuumTable + '_>, SQLError> {
        panic!("ordinary VACUUM must not rewrite tuples")
    }
}
impl VacuumStorage for Fixture {
    fn reclaim_obsolete(&self) -> StorageBackendResult<()> {
        self.operation("reclaim")
    }
    fn finish_reclamation(
        &self,
        scope: uqa_storage::StorageReclamation,
    ) -> StorageBackendResult<()> {
        match scope {
            uqa_storage::StorageReclamation::Database => self.reclaim_obsolete(),
            uqa_storage::StorageReclamation::IndexMaintenance => self.operation("index cleanup"),
        }
    }
    fn vacuum(&self) -> StorageBackendResult<()> {
        self.operation("compact")
    }
    fn clear_btree_indexes(&self, _: &str) -> StorageBackendResult<()> {
        panic!("ordinary VACUUM must not clear indexes")
    }
}
impl VacuumRows for Fixture {
    fn restore_document(
        &self,
        _: &str,
        _: uqa_core::DocId,
        _: StoredDocument,
        _: crate::mutation::publication::DocumentVectors,
    ) -> Result<(), SQLError> {
        panic!("ordinary VACUUM must not rewrite tuples")
    }
    fn refresh_indexes(&self, _: &str) -> StorageBackendResult<()> {
        panic!("ordinary VACUUM must not rebuild indexes")
    }
    fn note_table_data_changed(&self) {
        panic!("ordinary VACUUM must not publish data changes")
    }
}
impl RelationMaintenance for Fixture {
    fn select_targets(
        &self,
        name: Option<&str>,
        _: bool,
        _: MaintenanceRequest,
    ) -> Result<Vec<SelectedAnalyzeTarget>, SQLError> {
        if let Some(name) = name.filter(|name| *name != "t") {
            return Err(SQLError::UnknownTable(name.into()));
        }
        let target = analyze::AnalyzeTarget {
            name: name.unwrap_or("t").into(),
            object_id: [1; 16],
            partitioned: false,
        };
        Ok(vec![if name.is_some() {
            SelectedAnalyzeTarget::Named(target)
        } else {
            SelectedAnalyzeTarget::Discovered(target)
        }])
    }
    fn vacuum_target(
        &self,
        _: &SelectedAnalyzeTarget,
        _: &uqa_sql::maintenance::VacuumOptions,
    ) -> StorageBackendResult<bool> {
        Ok(!self.denied.get())
    }
    fn analyze_target(
        &self,
        _: SelectedAnalyzeTarget,
        _: &[String],
        _: MaintenanceRequest,
    ) -> StorageBackendResult<()> {
        self.operation("analyze")
    }
}
impl VacuumTransactions for Fixture {
    fn depth(&self) -> usize {
        self.depth.get()
    }
}

fn statement(options: &[&str], target: Option<&str>) -> VacuumStmt {
    VacuumStmt {
        options: options
            .iter()
            .map(|name| VacuumOption {
                name: (*name).into(),
                value: None,
            })
            .collect(),
        targets: target
            .into_iter()
            .map(|name| VacuumTarget {
                catalog: None,
                table: name.into(),
                include_descendants: true,
                columns: vec![],
            })
            .collect(),
    }
}

#[test]
fn vacuum_routes_reclamation_before_analysis_and_keeps_database_stats_separate() {
    for (options, target, expected) in [
        (vec![], None, vec!["reclaim"]),
        (vec![], Some("t"), vec!["index cleanup"]),
        (vec!["analyze"], Some("t"), vec!["index cleanup", "analyze"]),
        (vec!["full"], None, vec!["compact"]),
        (vec!["only_database_stats"], None, vec![]),
    ] {
        let fixture = Fixture::default();
        run_vacuum(&fixture.context(), &statement(&options, target)).unwrap();
        assert_eq!(*fixture.calls.borrow(), expected);
    }
}

#[test]
fn vacuum_validates_before_reclaiming_and_preserves_resource_failures() {
    for (options, target, depth, state) in [
        (vec!["invalid"], None, 1, "42601"),
        (vec![], None, 1, "25001"),
        (vec!["full", "disable_page_skipping"], None, 1, "0A000"),
        (vec![], Some("missing"), 1, "25001"),
        (vec!["invalid"], None, 0, "42601"),
        (vec![], Some("missing"), 0, "42P01"),
    ] {
        let fixture = Fixture::default();
        fixture.depth.set(depth);
        let error = run_vacuum(&fixture.context(), &statement(&options, target)).unwrap_err();
        assert_eq!(error.sqlstate(), Some(state));
        assert!(fixture.calls.borrow().is_empty());
    }
    let denied = Fixture::default();
    denied.denied.set(true);
    run_vacuum(
        &denied.context(),
        &statement(&["full", "analyze"], Some("t")),
    )
    .unwrap();
    assert!(denied.calls.borrow().is_empty());
    for full in [false, true] {
        for (failure, state) in [
            (
                StorageBackendError::from(uqa_core::QueryCancelled::USER_REQUEST),
                "57014",
            ),
            (
                StorageBackendError::from(uqa_core::memory::MemoryError::Limit {
                    required: 2,
                    limit: 1,
                }),
                "53200",
            ),
        ] {
            let fixture = Fixture::default();
            *fixture.failure.borrow_mut() = Some(failure);
            let options = if full {
                vec!["full", "analyze"]
            } else {
                vec!["analyze"]
            };
            let error = run_vacuum(&fixture.context(), &statement(&options, None)).unwrap_err();
            assert_eq!(error.sqlstate(), Some(state));
            assert_eq!(
                *fixture.calls.borrow(),
                [if full { "compact" } else { "reclaim" }]
            );
        }
    }
}
