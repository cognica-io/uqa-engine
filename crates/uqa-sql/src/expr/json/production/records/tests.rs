//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

struct Builtins;

impl EngineHook for Builtins {
    fn nextval(&self, _: &str) -> Result<i64> {
        unreachable!()
    }
    fn currval(&self, _: &str) -> Result<i64> {
        unreachable!()
    }
    fn setval(&self, _: &str, _: i64, _: bool) -> Result<i64> {
        unreachable!()
    }
}

#[test]
fn record_rows_hold_their_own_conversions_and_release_on_error_or_early_drop() {
    for name in ["json_to_recordset", "jsonb_to_recordset"] {
        let function = JSONFunction::lookup(name).unwrap();
        let names = ["n".into(), "v".into()];
        let types = ["integer".into(), "jsonb".into()];
        let read = |text: &str, control: &ProductionControl<'_>| {
            rows(
                function,
                None,
                &[(None, Value::Str(text.to_owned()))],
                (&names, &types),
                &Builtins,
                control,
            )
        };
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let memory = MemoryBudget::new(1024 * 128);
        let control = ProductionControl::new(&memory, &original, &invoking);
        let text = r#"[{"n":2,"v":[1]},{"n":3}]"#;
        let row = read(text, &control)
            .unwrap()
            .into_owned_iter()
            .next()
            .unwrap();
        assert_eq!(row[0], Value::Int(2));
        assert_eq!(row[1], Value::JsonB("[1]".into()));
        assert!(row.reserved_bytes() > 0);
        assert_eq!(row.reserved_bytes(), memory.used());
        drop(row);
        assert_eq!(memory.used(), 0);
        let error = read(r#"[{"n":1},{"n":"bad"}]"#, &control)
            .err()
            .expect("invalid second row");
        assert_eq!(error.sqlstate(), Some("22P02"));
        assert_eq!(memory.used(), 0);
        let empty = MemoryBudget::new(0);
        let denied = ProductionControl::new(&empty, &original, &invoking);
        let error = read(text, &denied).err().expect("input admission");
        assert_eq!(error.sqlstate(), Some("53200"));
        assert_eq!(empty.used(), 0);
        for first in [true, false] {
            let cancelled = &CancellationToken::new();
            let live = CancellationToken::new();
            cancelled.cancel();
            let stop = if first {
                ProductionControl::new(&memory, cancelled, &live)
            } else {
                ProductionControl::new(&memory, &live, cancelled)
            };
            let error = read(text, &stop).err().expect("cancelled conversion");
            assert_eq!(error.sqlstate(), Some("57014"));
            assert_eq!(memory.used(), 0);
        }
    }
}

#[test]
fn record_inputs_follow_the_selected_signature_and_keep_the_last_duplicate() {
    let control = ProductionControl::uncontrolled();
    let row = rows(
        JSONFunction::lookup("json_to_record").unwrap(),
        None,
        &[(
            None,
            Value::Str(r#"{"a":1,"a":2,"b":null,"other":false}"#.into()),
        )],
        (
            &["a".into(), "b".into(), "c".into()],
            &["integer".into(), "text".into(), "integer".into()],
        ),
        &Builtins,
        &control,
    )
    .unwrap()
    .into_owned_iter()
    .next()
    .unwrap();
    assert_eq!(*row, [Value::Int(2), Value::Null, Value::Null]);
}
