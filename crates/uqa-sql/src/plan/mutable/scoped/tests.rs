//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::plan::UnifiedPlan;
use std::cell::RefCell;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn caller_owned_visitor_observes_lexical_names_and_stops_at_its_first_error() {
    struct Tables<'a> {
        seen: &'a RefCell<Vec<(String, bool, bool)>>,
        stop: bool,
    }

    impl OwnedScopedPlanVisitor for Tables<'_> {
        fn source(
            &mut self,
            source: MutableSourcePlan,
            visible: &dyn Fn(&str) -> bool,
        ) -> Result<(MutableSourcePlan, bool), SQLError> {
            if let SourcePlan::Table { name, .. } = &*source {
                self.seen
                    .borrow_mut()
                    .push((name.clone(), visible("a"), visible("inherited")));
                if self.stop && name == "a" {
                    return Err(SQLError::Internal("relation visit stopped".into()));
                }
            }
            Ok((source, true))
        }
    }

    let sql = "WITH a AS (SELECT * FROM external_table), b AS (SELECT * FROM a) SELECT * FROM (SELECT * FROM b) nested";
    let syntax = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
    for stop in [false, true] {
        let budget = MemoryBudget::new(1 << 20);
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let seen = RefCell::new(Vec::new());
        let result = syntax.copy_for_rewrite(&control).unwrap().visit_scoped_in(
            &control,
            &|name| name == "inherited",
            &mut Tables { seen: &seen, stop },
        );
        if stop {
            assert!(
                matches!(result, Err(SQLError::Internal(ref message)) if message.as_str() == "relation visit stopped")
            );
        } else {
            result.unwrap();
        }
        let expected = [
            ("external_table".to_owned(), false, true),
            ("a".to_owned(), true, true),
            ("b".to_owned(), true, true),
        ];
        assert_eq!(&**seen.borrow(), &expected[..if stop { 2 } else { 3 }]);
        assert_eq!(budget.used(), 0);
    }
}
