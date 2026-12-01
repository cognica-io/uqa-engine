//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! End-to-end Cypher executor tests on `MemoryGraphStore`.

use std::collections::BTreeMap;

use uqa_core::{Edge, Value, Vertex};
use uqa_graph::{
    agtype::AGTYPE_KIND_KEY,
    cypher::{parse_cypher, CypherError, CypherExecutor},
    GraphStore, MemoryGraphStore,
};

fn corpus() -> MemoryGraphStore {
    let mut g = MemoryGraphStore::new();
    g.create_graph("g").unwrap();
    let mk = |id: u64, label: &str, props: &[(&str, Value)]| {
        let mut v = Vertex::new(id, label);
        for (k, val) in props {
            v.properties.insert((*k).into(), val.clone());
        }
        v
    };
    g.add_vertex(
        mk(
            1,
            "Person",
            &[
                ("name", Value::Str("alice".into())),
                ("age", Value::Int(30)),
            ],
        ),
        "g",
    )
    .unwrap();
    g.add_vertex(
        mk(
            2,
            "Person",
            &[("name", Value::Str("bob".into())), ("age", Value::Int(40))],
        ),
        "g",
    )
    .unwrap();
    g.add_vertex(
        mk(
            3,
            "Person",
            &[
                ("name", Value::Str("carol".into())),
                ("age", Value::Int(25)),
            ],
        ),
        "g",
    )
    .unwrap();
    g.add_vertex(mk(10, "City", &[("name", Value::Str("sf".into()))]), "g")
        .unwrap();
    g.add_vertex(mk(11, "City", &[("name", Value::Str("ny".into()))]), "g")
        .unwrap();
    g.add_edge(Edge::new(100, 1, 2, "KNOWS"), "g").unwrap();
    g.add_edge(Edge::new(101, 2, 3, "KNOWS"), "g").unwrap();
    g.add_edge(Edge::new(110, 1, 10, "LIVES_IN"), "g").unwrap();
    g.add_edge(Edge::new(111, 2, 10, "LIVES_IN"), "g").unwrap();
    g.add_edge(Edge::new(112, 3, 11, "LIVES_IN"), "g").unwrap();
    g
}

fn run(src: &str) -> (Vec<String>, Vec<BTreeMap<String, Value>>) {
    let g = corpus();
    let exec = CypherExecutor::new(&g, "g");
    let query = parse_cypher(src).unwrap();
    exec.execute(&query).unwrap()
}

#[test]
fn return_node_property() {
    let (cols, rows) = run("MATCH (n:Person) RETURN n.name");
    assert_eq!(cols, vec!["n.name".to_string()]);
    let names: Vec<String> = rows
        .iter()
        .filter_map(|r| match r.get("n.name") {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names.len(), 3);
    assert!(names.contains(&"alice".into()));
}

#[test]
fn where_filters_results() {
    let (_, rows) = run("MATCH (n:Person) WHERE n.age > 28 RETURN n.name");
    let names: Vec<String> = rows
        .iter()
        .filter_map(|r| match r.get("n.name") {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"alice".into()));
    assert!(names.contains(&"bob".into()));
}

#[test]
fn match_relationship_fixed_one_hop() {
    let (_, rows) = run("MATCH (a:Person)-[:KNOWS]->(b:Person) RETURN a.name AS a, b.name AS b");
    let pairs: Vec<(String, String)> = rows
        .iter()
        .filter_map(|r| match (r.get("a"), r.get("b")) {
            (Some(Value::Str(a)), Some(Value::Str(b))) => Some((a.clone(), b.clone())),
            _ => None,
        })
        .collect();
    assert!(pairs.contains(&("alice".into(), "bob".into())));
    assert!(pairs.contains(&("bob".into(), "carol".into())));
}

#[test]
fn zero_length_named_path_retains_its_start_vertex_once() {
    let mut store = MemoryGraphStore::new();
    store.create_graph("walk").unwrap();
    for id in 1..=2 {
        let mut v = Vertex::new(id, "n");
        v.properties.insert("i".into(), Value::Int(id as i64));
        store.add_vertex(v, "walk").unwrap();
    }
    store.add_edge(Edge::new(9, 1, 2, "e"), "walk").unwrap();
    let executor = CypherExecutor::new(&store, "walk");
    // PostgreSQL 18.4 / Apache AGE 1.8.0, including the matched endpoints.
    let expected = [[0, 1, 0, 1, 1], [1, 2, 1, 1, 2]];
    for max_hops in [0, 1] {
        let query = format!("MATCH p=(a:n {{i:1}})-[:e*0..{max_hops}]->(b) RETURN length(p) AS steps, size(nodes(p)) AS vertices, size(relationships(p)) AS edges, a.i AS origin, b.i AS reached ORDER BY reached");
        let (cols, rows) = executor.execute(&parse_cypher(&query).unwrap()).unwrap();
        assert_eq!(cols, ["steps", "vertices", "edges", "origin", "reached"]);
        assert_eq!(rows.len(), max_hops + 1);
        for (row, values) in rows.iter().zip(expected) {
            for (name, expected) in cols.iter().zip(values) {
                assert_eq!(row[name], Value::Int(expected));
            }
        }
    }
}

#[test]
fn variable_length_path() {
    let (_, rows) =
        run("MATCH (a:Person {name: 'alice'})-[:KNOWS*1..2]->(b:Person) RETURN b.name AS name");
    let names: Vec<String> = rows
        .iter()
        .filter_map(|r| match r.get("name") {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    // alice -> bob (1 hop), alice -> bob -> carol (2 hops).
    assert!(names.contains(&"bob".into()));
    assert!(names.contains(&"carol".into()));
}

#[test]
fn aggregate_count_groups_by_label() {
    let (_, rows) = run("MATCH (p:Person)-[:LIVES_IN]->(c:City) \
         RETURN c.name AS city, count(*) AS n \
         ORDER BY city");
    let lookup: BTreeMap<String, i64> = rows
        .iter()
        .filter_map(|r| match (r.get("city"), r.get("n")) {
            (Some(Value::Str(c)), Some(Value::Int(n))) => Some((c.clone(), *n)),
            _ => None,
        })
        .collect();
    assert_eq!(lookup.get("sf"), Some(&2));
    assert_eq!(lookup.get("ny"), Some(&1));
}

#[test]
fn order_by_skip_limit() {
    let (_, rows) =
        run("MATCH (n:Person) RETURN n.name AS name ORDER BY n.age DESC SKIP 1 LIMIT 1");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("name"), Some(&Value::Str("alice".into())));
}

#[test]
fn distinct_dedupes_results() {
    let (_, rows) = run("MATCH (p:Person)-[:LIVES_IN]->(c:City) RETURN DISTINCT c.name AS city");
    let names: Vec<String> = rows
        .iter()
        .filter_map(|r| match r.get("city") {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len());
}

#[test]
fn with_pipeline_filters() {
    let (_, rows) = run("MATCH (n:Person) \
         WITH n.name AS name, n.age AS age WHERE age > 28 \
         RETURN name ORDER BY age DESC");
    let names: Vec<String> = rows
        .iter()
        .filter_map(|r| match r.get("name") {
            Some(Value::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["bob".to_string(), "alice".to_string()]);
}

#[test]
fn optional_match_pads_unmatched() {
    let (_, rows) = run("MATCH (p:Person {name: 'alice'}) \
         OPTIONAL MATCH (p)-[:DOES_NOT_EXIST]->(x) \
         RETURN p.name AS name");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("name"), Some(&Value::Str("alice".into())));
}

#[test]
fn function_calls_id_and_labels() {
    let (_, rows) =
        run("MATCH (n:Person) WHERE n.name = 'alice' RETURN id(n) AS i, labels(n) AS l");
    assert_eq!(rows[0].get("i"), Some(&Value::Int(1)));
    if let Some(Value::List(items)) = rows[0].get("l") {
        assert_eq!(items.len(), 1);
        assert_eq!(items[0], Value::Str("Person".into()));
    } else {
        panic!("expected labels list");
    }
}

#[test]
fn path_projection_functions_reject_malformed_tagged_envelopes() {
    let malformed = Value::Map(BTreeMap::from([(
        AGTYPE_KIND_KEY.to_string(),
        Value::Str("path".into()),
    )]));
    for function in ["nodes", "relationships"] {
        let graph = corpus();
        let executor = CypherExecutor::new(&graph, "g")
            .with_params(BTreeMap::from([("p".to_string(), malformed.clone())]));
        let query = parse_cypher(&format!("RETURN {function}($p)")).unwrap();
        let error = executor.execute(&query).unwrap_err();
        assert!(matches!(error, CypherError::Storage(_)));
        assert!(error.to_string().contains("missing its elements"));
    }

    let malformed_elements = Value::Map(BTreeMap::from([
        (AGTYPE_KIND_KEY.to_string(), Value::Str("path".into())),
        ("elements".to_string(), Value::List(vec![Value::Int(1)])),
    ]));
    let graph = corpus();
    let executor = CypherExecutor::new(&graph, "g")
        .with_params(BTreeMap::from([("p".to_string(), malformed_elements)]));
    let query = parse_cypher("RETURN nodes($p)").unwrap();
    assert!(matches!(
        executor.execute(&query),
        Err(CypherError::Storage(_))
    ));
}

#[test]
fn independent_node_matches_preserve_age_multiplicity_and_optional_padding() {
    // Independently captured from PostgreSQL 18.6 with Apache AGE 1.8.0.
    let cases: &[(&str, &[&[Option<&str>]])] = &[
        (
            "UNWIND [{n:'bob', c:'sf'}, {n:'alice', c:'ny'}, {n:'bob', c:'sf'}] AS pair \
             MATCH (p:Person {name:pair.n}), (c:City {name:pair.c}) \
             RETURN p.name AS name, c.name AS city ORDER BY name, city",
            &[
                &[Some("alice"), Some("ny")],
                &[Some("bob"), Some("sf")],
                &[Some("bob"), Some("sf")],
            ],
        ),
        (
            "UNWIND ['bob', 'missing', 'alice', 'bob'] AS name \
             OPTIONAL MATCH (p:Person {name:name}), (c:City) \
             RETURN name, p.name AS person, c.name AS city ORDER BY name, person, city",
            &[
                &[Some("alice"), Some("alice"), Some("ny")],
                &[Some("alice"), Some("alice"), Some("sf")],
                &[Some("bob"), Some("bob"), Some("ny")],
                &[Some("bob"), Some("bob"), Some("ny")],
                &[Some("bob"), Some("bob"), Some("sf")],
                &[Some("bob"), Some("bob"), Some("sf")],
                &[Some("missing"), None, None],
            ],
        ),
        (
            "UNWIND ['bob', 'alice'] AS name \
             MATCH (p:Person {name:name}), (q:Person {age:p.age}) \
             RETURN p.name AS person, q.name AS other ORDER BY person, other",
            &[&[Some("alice"), Some("alice")], &[Some("bob"), Some("bob")]],
        ),
        (
            "UNWIND ['bob', 'alice'] AS name \
             MATCH (:Person {name:name}), (c:City) \
             RETURN name, c.name AS city ORDER BY name, city",
            &[
                &[Some("alice"), Some("ny")],
                &[Some("alice"), Some("sf")],
                &[Some("bob"), Some("ny")],
                &[Some("bob"), Some("sf")],
            ],
        ),
    ];
    for &(query, expected) in cases {
        let (columns, rows) = run(query);
        let actual: Vec<Vec<Value>> = rows
            .iter()
            .map(|row| columns.iter().map(|column| row[column].clone()).collect())
            .collect();
        let expected: Vec<Vec<Value>> = expected
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.map_or(Value::Null, |value| Value::Str(value.into())))
                    .collect()
            })
            .collect();
        assert_eq!(actual, expected, "{query}");
    }
}

#[test]
fn batched_node_matches_keep_seed_order_before_skip_and_limit() {
    let (_, rows) = run("UNWIND ['bob', 'alice', 'bob'] AS name \
         MATCH (p:Person {name:name}), (c:City) \
         RETURN p.name AS person, c.name AS city SKIP 1 LIMIT 3");
    let actual: Vec<_> = rows
        .iter()
        .map(|row| (row["person"].clone(), row["city"].clone()))
        .collect();
    assert_eq!(
        actual,
        [("bob", "ny"), ("alice", "sf"), ("alice", "ny")]
            .map(|(person, city)| (Value::Str(person.into()), Value::Str(city.into())))
    );
}

#[test]
fn node_match_batches_return_signed_age_graph_ids() {
    let mut graph = corpus();
    graph
        .add_vertex(Vertex::new(u64::MAX, "High"), "g")
        .unwrap();
    for (label, expected) in [("n:High", "id(n)"), (":High", "-1")] {
        let query = parse_cypher(&format!(
            "UNWIND [1, 2] AS x MATCH ({label}) RETURN x, {expected} AS id"
        ))
        .unwrap();
        let (_, rows) = CypherExecutor::new(&graph, "g").execute(&query).unwrap();
        assert_eq!(rows.len(), 2);
        for (row, x) in rows.iter().zip([1, 2]) {
            assert_eq!(
                (row["x"].clone(), row["id"].clone()),
                (Value::Int(x), Value::Int(-1))
            );
        }
    }
    assert!(graph.next_vertex_id().is_err());
}

#[test]
fn regex_matches_postgresql_18_results_and_diagnostics_under_c_collation() {
    let store = corpus();
    let query = parse_cypher("RETURN $subject =~ $pattern AS matched").unwrap();
    for line in include_str!("fixtures/cypher_regex_oracle.expected.txt").lines() {
        let (subject, pattern, expected): (Option<String>, Option<String>, Option<String>) =
            serde_json::from_str(line).unwrap();
        let params = BTreeMap::from([
            ("subject".into(), subject.map_or(Value::Null, Value::Str)),
            ("pattern".into(), pattern.map_or(Value::Null, Value::Str)),
        ]);
        let actual = match CypherExecutor::new(&store, "g")
            .with_params(params)
            .execute(&query)
        {
            Ok((_, rows)) => match &rows[0]["matched"] {
                Value::Null => None,
                Value::Bool(value) => Some(value.to_string()),
                value => panic!("unexpected result for {line}: {value:?}"),
            },
            Err(CypherError::Diagnostic(error)) => {
                Some(format!("{} {}", error.sqlstate, error.message))
            }
            Err(error) => panic!("unexpected error for {line}: {error}"),
        };
        assert_eq!(actual, expected, "{line}");
    }
}
