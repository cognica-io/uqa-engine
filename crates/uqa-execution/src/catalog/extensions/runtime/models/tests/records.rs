//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_storage::model_records::{
    MemoryModelRecords, ModelChange, ModelEdit, ModelNamespace, ModelWrite,
};

struct Candidate {
    data: MemoryModelRecords,
    namespace: ModelNamespace,
}

impl ModelHost for Candidate {
    fn check_value(
        &self,
        field: &ModelField,
        value: &Value,
        control: &ModelControl,
    ) -> Result<(), SQLError> {
        Host::default().check_value(field, value, control)
    }
    fn read(&mut self, _: Read<'_>, page: &mut PageWriter<'_>) -> Result<(), SQLError> {
        page.fill(self.namespace, RecordSource::Memory(&self.data))
    }
    fn stage(&mut self, batch: EvaluatedBatch<'_>) -> Result<(), SQLError> {
        batch.stage(self.namespace, RecordTarget::Memory(&mut self.data))
    }
}

#[test]
fn borrowed_effects_drive_private_records_and_resume_only_after_the_provider_returns() {
    let namespace = ModelNamespace::new([31; 16], [1; 16]).unwrap();
    let mut source = MemoryModelRecords::default();
    let memory = MemoryBudget::new(1 << 17);
    let cancel = CancellationToken::default();
    let control = uqa_storage::read_control::StorageReadControl::new(&memory, &cancel);
    source
        .apply(
            namespace,
            ModelWrite::Stage(&[ModelChange {
                section: ENTITY.0,
                key: b"b",
                edit: ModelEdit::Replace {
                    expected: None,
                    replacement: Some(b"2"),
                },
            }]),
            &control,
        )
        .unwrap();
    let command = registry(Script::Write);
    let write = |data: MemoryModelRecords| {
        command
            .model_runtime(PACKAGE, KEY)
            .unwrap()
            .begin(
                FIRST,
                configuration(),
                COMMAND,
                Candidate { data, namespace },
                &memory,
                &cancel,
            )
            .unwrap()
            .advance()
    };
    let ModelStep::Complete { host, result } = write(source.clone()).unwrap() else {
        panic!("expected command completion")
    };
    assert_eq!(result.as_deref(), Some(&RESULT));
    drop(result);
    assert_eq!(source.len(), 1);
    assert_eq!(host.data.len(), 2);
    assert!(matches!(write(host.data.clone()),Err(error) if error.sqlstate()==Some("40001")));
    let reader = registry(Script::Read);
    let cursor = reader
        .model_runtime(PACKAGE, KEY)
        .unwrap()
        .begin(FIRST, configuration(), SCAN, host, &memory, &cancel)
        .unwrap();
    let ModelStep::Rows { batch, cursor } = cursor.advance().unwrap() else {
        panic!("expected first page")
    };
    assert_eq!(*batch.rows().next().unwrap()[0], RESULT);
    drop(batch);
    assert!(matches!(
        cursor.advance().unwrap(),
        ModelStep::Complete { result: None, .. }
    ));
    assert_eq!(memory.used(), 0);
}

#[test]
fn malformed_stored_payload_fails_before_a_row_can_escape() {
    let namespace = ModelNamespace::new([17; 16], [1; 16]).unwrap();
    let mut data = MemoryModelRecords::default();
    let memory = MemoryBudget::new(1 << 17);
    let cancel = CancellationToken::default();
    let control = uqa_storage::read_control::StorageReadControl::new(&memory, &cancel);
    data.apply(
        namespace,
        ModelWrite::Stage(&[ModelChange {
            section: ENTITY.0,
            key: b"a",
            edit: ModelEdit::Replace {
                expected: None,
                replacement: Some(b"!"),
            },
        }]),
        &control,
    )
    .unwrap();
    let reader = registry(Script::Read);
    let cursor = reader
        .model_runtime(PACKAGE, KEY)
        .unwrap()
        .begin(
            FIRST,
            configuration(),
            SCAN,
            Candidate { data, namespace },
            &memory,
            &cancel,
        )
        .unwrap();
    assert!(matches!(cursor.advance(),Err(error) if error.sqlstate()==Some("XX001")));
    assert_eq!(memory.used(), 0);
}
