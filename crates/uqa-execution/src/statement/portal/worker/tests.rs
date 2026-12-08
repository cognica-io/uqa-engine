//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::{
    query::consumer::QueryRowConsumer, OwnedPhysicalRow, PhysicalRow, PhysicalScanDirection,
    RowSchema,
};
use std::{cell::Cell, sync::mpsc};
use uqa_sql::{plan::UnifiedPlan, ColumnType};

type PortalChannels = (
    WorkerRowConsumer<Vec<Value>>,
    mpsc::Sender<ResumableQueryRequest>,
    mpsc::Receiver<ResumableQueryResponse<Vec<Value>>>,
);

fn channels(directional: bool) -> PortalChannels {
    let (request_tx, requests) = mpsc::channel();
    let (responses, response_rx) = mpsc::channel();
    (
        WorkerRowConsumer {
            diagnostics: QueryDiagnostics::request_scope(None),
            requests,
            responses,
            direction: Cell::new(PhysicalScanDirection::Forward),
            output: WorkerOutput::Portal { directional },
            project: std::convert::identity,
            batch: RefCell::new(None),
            closed: Cell::new(false),
            public_width: Cell::new(0),
        },
        request_tx,
        response_rx,
    )
}

#[test]
fn duplicate_output_names_retain_their_positional_metadata() {
    let (consumer, _requests, responses) = channels(false);
    let columns = vec!["value".into(), "value".into(), "value".into()];
    let types = vec![
        Some(ColumnType::Integer),
        Some(ColumnType::Text),
        Some(ColumnType::Text),
    ];
    consumer
        .begin(
            &columns,
            &RowSchema::with_types(columns.clone(), types.clone()).with_column_collations([
                None,
                Some(950),
                Some(951),
            ]),
        )
        .unwrap();
    let ResumableQueryResponse::Started { schema } = responses.recv().unwrap() else {
        panic!("metadata must precede rows");
    };
    assert_eq!(schema.columns(), columns);
    assert_eq!(schema.column_types(), types);
    assert_eq!(schema.column_collation(0), Some(0));
    assert_eq!(schema.column_collation(1), Some(950));
    assert_eq!(schema.column_collation(2), Some(951));
}

#[test]
fn reordered_output_names_resolve_types_from_their_schema_positions() {
    let (consumer, _requests, responses) = channels(false);
    consumer
        .begin(
            &["visible".into()],
            &RowSchema::with_types(
                vec!["internal".into(), "visible".into()],
                vec![Some(ColumnType::Integer), Some(ColumnType::Text)],
            )
            .with_column_collations([None, Some(950)]),
        )
        .unwrap();
    let ResumableQueryResponse::Started { schema } = responses.recv().unwrap() else {
        panic!("expected startup metadata");
    };
    assert_eq!(schema.column_types(), [Some(ColumnType::Text)]);
    assert_eq!(schema.column_collation(0), Some(950));
    assert_eq!(schema.physical_width(), 1);
    assert_eq!(schema.position("internal"), None);
}

#[test]
fn rows_use_public_width_without_exposing_internal_values() {
    for (public_width, expected) in [
        (1, vec![Value::Int(10)]),
        (3, vec![Value::Int(10), Value::Int(20), Value::Null]),
    ] {
        let (consumer, requests, responses) = channels(false);
        let schema = RowSchema::new(vec!["a".into(), "b".into()]);
        consumer.public_width.set(public_width);
        requests.send(ResumableQueryRequest::Close).unwrap();
        let control = consumer
            .consume(OwnedPhysicalRow::new(
                schema,
                PhysicalRow::from_values(vec![Value::Int(10), Value::Int(20)]),
            ))
            .unwrap();
        assert!(matches!(control, QueryConsumerControl::Stop));
        let ResumableQueryResponse::Row(values) = responses.recv().unwrap() else {
            panic!("expected positional row");
        };
        assert_eq!(values, expected);
        assert!(consumer.closed.get());
    }
}

#[test]
fn directional_requests_preserve_reverse_steps_and_rewind_handshake() {
    let (consumer, requests, responses) = channels(true);
    requests
        .send(ResumableQueryRequest::Step(
            PhysicalScanDirection::Backward,
            None,
        ))
        .unwrap();
    assert!(matches!(
        consumer.direction_exhausted().unwrap(),
        QueryConsumerControl::Continue
    ));
    assert!(matches!(
        responses.recv().unwrap(),
        ResumableQueryResponse::Eof
    ));
    assert_eq!(consumer.scan_direction(), PhysicalScanDirection::Backward);
    requests.send(ResumableQueryRequest::Rewind(None)).unwrap();
    assert!(matches!(
        consumer.wait_for_request().unwrap(),
        QueryConsumerControl::Rewind
    ));
    requests.send(ResumableQueryRequest::Close).unwrap();
    assert!(matches!(
        consumer.rewound().unwrap(),
        QueryConsumerControl::Stop
    ));
    assert!(matches!(
        responses.recv().unwrap(),
        ResumableQueryResponse::Rewound
    ));
}

#[test]
fn forward_only_rewind_is_an_error_and_disconnect_stops_the_consumer() {
    let (consumer, requests, responses) = channels(false);
    requests.send(ResumableQueryRequest::Rewind(None)).unwrap();
    let error = consumer.wait_for_request().expect_err("rewind must fail");
    assert!(
        matches!(error, SQLError::Internal(message) if message == "forward-only cursor worker received a rewind request")
    );
    drop(responses);
    assert!(matches!(
        consumer.direction_exhausted().unwrap(),
        QueryConsumerControl::Stop
    ));
    assert!(consumer.closed.get());
}

#[test]
fn dropping_the_worker_closes_and_joins_its_thread() {
    let (requests, request_rx) = mpsc::channel();
    let (_response_tx, responses) = mpsc::channel();
    let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = closed.clone();
    let join = std::thread::spawn(move || {
        if matches!(request_rx.recv(), Ok(SessionPortalWorkerRequest::Close)) {
            observed.store(true, std::sync::atomic::Ordering::Release);
        }
    });
    drop(SessionPortalWorker {
        requests,
        responses,
        join: Some(join),
    });
    assert!(closed.load(std::sync::atomic::Ordering::Acquire));
}

struct ScopeCapture(Option<&'static str>);

impl StatementQueryContexts<()> for ScopeCapture {
    fn statement_scope(
        &self,
        _: Option<&uqa_sql::catalog::roles::RoleReference>,
    ) -> Result<crate::query::CTEScope<()>, SQLError> {
        if let Some(sqlstate) = self.0 {
            return Err(SQLError::Routine {
                sqlstate: sqlstate.into(),
                message: "scope admission failed".into(),
            });
        }
        panic!("a portal must wait for a step before capturing its catalog scope")
    }
    fn query_context(&self) -> crate::query::statement::context::QueryContext<'_, ()> {
        panic!("an unopened portal cannot execute a query")
    }
    fn row_lock_context(&self) -> crate::query::locking::RowLockContext<'_, ()> {
        panic!("an unopened worker cannot request row locks")
    }
    fn with_expression_context(
        &self,
        _: &crate::query::CTEScope<()>,
        _: &[SQLParam],
        _: &mut crate::statement::context::queries::StatementExpressionOperation<'_>,
    ) -> Result<uqa_sql::SQLResult, SQLError> {
        panic!("an unopened worker cannot evaluate expressions")
    }
}

fn scope_thread_context() -> crate::statement::thread_context::StatementThreadContext {
    crate::statement::thread_context::StatementThreadContext {
        portal: crate::statement::portal::ActivePortal::default(),
        retained_rows: crate::query::sources::retained_source::RetainedRowContext::default(),
        io: uqa_core::io_usage::IOContext::default(),
        regex_cache: None,
        temporal_input: uqa_sql::expr::TemporalInputContext {
            transaction_clock_micros: Some(313),
            date_order: uqa_core::TemporalDateOrder::DayMonthYear,
            interval_style: uqa_core::TemporalIntervalStyle::SQLStandard,
            time_zone: uqa_core::TemporalTimeZone::UTC,
            abbreviations: uqa_core::TimeZoneAbbreviations::UTC,
        },
        cancellation: Some(uqa_core::CancellationToken::new()),
    }
}

fn unopened_worker(directional: bool) -> Vec<SessionPortalWorkerResponse> {
    let (requests, request_rx) = mpsc::channel();
    let (response_tx, responses) = mpsc::channel();
    requests
        .send(SessionPortalWorkerRequest::Rewind(None))
        .unwrap();
    requests.send(SessionPortalWorkerRequest::Close).unwrap();
    let UnifiedPlan::Query(query) =
        UnifiedPlan::lower(uqa_sql::compile("SELECT 1").unwrap().remove(0))
    else {
        panic!("expected a query");
    };
    run(
        &ScopeCapture(None),
        &scope_thread_context(),
        &query,
        &[],
        directional,
        request_rx,
        response_tx,
    );
    responses.into_iter().collect()
}

#[test]
fn prestart_rewind_acknowledges_without_capturing_a_query_scope() {
    assert!(matches!(
        unopened_worker(true).as_slice(),
        [SessionPortalWorkerResponse::Rewound]
    ));
}

#[test]
fn prestart_forward_only_rewind_exits_without_capturing_a_query_scope() {
    assert!(unopened_worker(false).is_empty());
}

#[test]
fn scope_capture_failure_is_the_portals_only_response_after_its_first_step() {
    for sqlstate in ["53200", "57014"] {
        let (requests, request_rx) = mpsc::channel();
        let (response_tx, responses) = mpsc::channel();
        requests
            .send(SessionPortalWorkerRequest::Step(
                crate::PhysicalScanDirection::Forward,
                None,
            ))
            .unwrap();
        let UnifiedPlan::Query(query) =
            UnifiedPlan::lower(uqa_sql::compile("SELECT 1").unwrap().remove(0))
        else {
            panic!("query")
        };
        run(
            &ScopeCapture(Some(sqlstate)),
            &scope_thread_context(),
            &query,
            &[],
            false,
            request_rx,
            response_tx,
        );
        let responses = responses.into_iter().collect::<Vec<_>>();
        assert!(
            matches!(responses.as_slice(), [SessionPortalWorkerResponse::Error(error)] if error.sqlstate()==Some(sqlstate) && error.to_string()=="scope admission failed")
        );
    }
}

fn batch_request(
    count: usize,
    capture: bool,
    control: &uqa_storage::read_control::StorageReadControl,
) -> ResumableQueryRequest {
    let diagnostics =
        QueryDiagnostics::new(std::sync::Arc::default()).request_with_control(control.clone());
    ResumableQueryRequest::StepBatch {
        direction: PhysicalScanDirection::Forward,
        max_rows: NonZeroUsize::new(count).unwrap(),
        capture,
        diagnostics: Some(diagnostics),
    }
}

fn input_row(schema: &RowSchema, value: i64) -> OwnedPhysicalRow {
    OwnedPhysicalRow::new(
        schema.clone(),
        PhysicalRow::from_values(vec![Value::Int(value)]),
    )
}

#[test]
fn portal_batches_keep_exact_demand_and_count_moves_without_copying_rows() {
    let (consumer, requests, responses) = channels(true);
    let schema = RowSchema::new(vec!["x".into()]);
    consumer.public_width.set(1);
    let storage = uqa_storage::read_control::StorageReadControl::with_limit(64 << 10);
    requests.send(batch_request(4, true, &storage)).unwrap();
    assert_eq!(
        consumer.wait_for_request().unwrap(),
        QueryConsumerControl::Continue
    );
    for index in 1..4 {
        assert_eq!(
            consumer.consume(input_row(&schema, index)).unwrap(),
            QueryConsumerControl::Continue
        );
        assert!(matches!(
            responses.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    requests.send(batch_request(7, false, &storage)).unwrap();
    assert_eq!(
        consumer.consume(input_row(&schema, 4)).unwrap(),
        QueryConsumerControl::Continue
    );
    let ResumableQueryResponse::Batch(batch) = responses.recv().unwrap() else {
        panic!("row batch")
    };
    assert_eq!((batch.processed, batch.exhausted), (4, false));
    assert!(storage.memory().used() > 0);
    let mut rows = Vec::new();
    batch.append_to(&mut rows);
    assert_eq!(
        rows,
        (1..=4).map(|i| vec![Value::Int(i)]).collect::<Vec<_>>()
    );
    assert_eq!(storage.memory().used(), 0);
    for index in 5..10 {
        assert_eq!(
            consumer.consume(input_row(&schema, index)).unwrap(),
            QueryConsumerControl::Continue
        );
        assert_eq!(storage.memory().used(), 0);
        assert!(matches!(
            responses.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    requests.send(ResumableQueryRequest::Close).unwrap();
    assert_eq!(
        consumer.direction_exhausted().unwrap(),
        QueryConsumerControl::Stop
    );
    let ResumableQueryResponse::Batch(batch) = responses.recv().unwrap() else {
        panic!("count batch")
    };
    assert_eq!((batch.processed, batch.exhausted), (5, true));
    batch
        .visit(|_| panic!("MOVE copied an output row"))
        .unwrap();
}

#[test]
fn portal_batches_release_prior_rows_on_cancellation_and_yield_under_pressure() {
    let (consumer, requests, responses) = channels(false);
    let schema = RowSchema::new(vec!["x".into()]);
    consumer.public_width.set(1);
    let tiny = uqa_storage::read_control::StorageReadControl::with_limit(1);
    let ample = uqa_storage::read_control::StorageReadControl::with_limit(64 << 10);
    requests.send(batch_request(8, true, &tiny)).unwrap();
    consumer.wait_for_request().unwrap();
    requests.send(batch_request(8, true, &ample)).unwrap();
    consumer.consume(input_row(&schema, 17)).unwrap();
    let ResumableQueryResponse::Batch(batch) = responses.recv().unwrap() else {
        panic!("short batch")
    };
    assert_eq!((batch.processed, batch.exhausted), (1, false));
    let mut rows = Vec::new();
    batch.append_to(&mut rows);
    assert_eq!(rows, [vec![Value::Int(17)]]);
    assert_eq!(tiny.memory().used(), 0);
    consumer.consume(input_row(&schema, 18)).unwrap();
    assert!(ample.memory().used() > 0);
    ample.cancellation().cancel();
    assert_eq!(
        consumer
            .consume(input_row(&schema, 19))
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
    assert_eq!(ample.memory().used(), 0);
    assert!(matches!(
        responses.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
}
