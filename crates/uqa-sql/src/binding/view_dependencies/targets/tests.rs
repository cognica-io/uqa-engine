//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::plan::UnifiedPlan;

fn query(sql: &str) -> Box<QueryPlan> {
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
    else {
        panic!("expected query")
    };
    query
}

#[test]
fn relation_binding_publishes_completed_children_before_the_first_resolver_error() {
    let mut query = query(
        "WITH seed AS (SELECT * FROM public.seed), \
             b AS (SELECT * FROM seed JOIN ONLY public.base r ON true), \
             c AS (SELECT * FROM public.missing), d AS (SELECT * FROM late) SELECT * FROM d",
    );
    let mut calls = Vec::new();
    let result = bind(
        Root::Query(&mut query),
        &BTreeSet::new(),
        &mut |name, descendants| {
            calls.push((name.to_owned(), descendants));
            if name == "public.missing" {
                return Err(calls.len());
            }
            Ok(name.to_owned())
        },
    );
    assert_eq!(result, Err(3));
    assert_eq!(
        calls,
        [
            ("public.seed".into(), true),
            ("public.base".into(), false),
            ("public.missing".into(), true)
        ]
    );
    assert!(!query.relations_bound);
    let bound: Vec<_> = query
        .ctes
        .iter()
        .map(|cte| {
            let CTEPlanBody::Query(query) = &cte.body else {
                panic!("expected query CTE")
            };
            query.relations_bound
        })
        .collect();
    assert_eq!(bound, [true, true, false, false]);
}

#[test]
fn recursive_siblings_and_nested_declarations_have_their_own_visibility() {
    let mut query = query(
        "WITH RECURSIVE a AS (SELECT * FROM b), b AS (SELECT * FROM ONLY public.a) \
         SELECT (WITH nested AS (SELECT * FROM public.leaf) SELECT 1 FROM nested), \
                (SELECT 1 FROM nested) FROM outside",
    );
    let inherited = BTreeSet::from(["outside".to_owned()]);
    let mut names = Vec::new();
    bind(
        Root::Query(&mut query),
        &inherited,
        &mut |name, descendants| {
            names.push((name.to_owned(), descendants));
            Ok::<_, std::convert::Infallible>(name.to_owned())
        },
    )
    .unwrap();
    assert!(query.relations_bound);
    assert_eq!(
        names,
        [
            ("public.a".into(), false),
            ("public.leaf".into(), true),
            ("nested".into(), true)
        ]
    );
}
