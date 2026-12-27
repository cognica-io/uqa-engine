//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::io::Write;
use std::net::TcpStream;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use serde_json::json;
use uqa_engine::{SQLFunctionOptions, SQLFunctionVolatility};

use super::client::{compare_oracle, evidence, fields, Client, Fixture, Message};

#[test]
fn simple_query_messages_match_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/command_completion_oracle.expected.json"
    ));
}

#[test]
fn data_modifying_ctes_match_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/cte_commands_oracle.expected.json"
    ));
}

#[test]
fn command_cte_composition_matches_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/cte_command_composition_oracle.expected.json"
    ));
}

#[test]
fn result_fields_and_text_match_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/wire_result_oracle.expected.json"
    ));
}

#[test]
fn routine_planning_and_error_context_match_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/from_routine_planning_oracle.expected.json"
    ));
}

#[test]
fn case_result_modifiers_match_postgresql_over_tcp() {
    compare_oracle(include_str!("case_modifiers.json"));
}

#[test]
fn constant_and_rule_planning_match_postgresql_over_tcp() {
    for fixture in [
        include_str!("../../../../tests/parity/pg18/constant_planning_oracle.expected.json"),
        include_str!(
            "../../../../tests/parity/pg18/prepared_plan_error_order_oracle.expected.json"
        ),
        include_str!("../../../../tests/parity/pg18/rule_input_planning_oracle.expected.json"),
    ] {
        compare_oracle(fixture);
    }
}

#[test]
fn prepared_plan_selection_matches_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/prepared_plan_selection_oracle.expected.json"
    ));
}

#[test]
fn prepared_plan_cost_matches_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/prepared_plan_cost_oracle.expected.json"
    ));
}

#[test]
fn prepared_plan_settings_match_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/prepared_plan_settings_oracle.expected.json"
    ));
}

#[test]
fn prepared_plan_types_match_postgresql_over_tcp() {
    compare_oracle(include_str!(
        "../../../../tests/parity/pg18/prepared_plan_types_oracle.expected.json"
    ));
}

#[test]
fn rule_returning_error_preserves_primary_message_and_hint_fields() {
    let fixture = Fixture::new();
    fixture
        .engine
        .sql(
            "CREATE TABLE wire_rule_base(id integer); \
         CREATE VIEW wire_rule_view AS SELECT id FROM wire_rule_base; \
         CREATE RULE discard AS ON INSERT TO wire_rule_view DO INSTEAD NOTHING",
            &[],
        )
        .unwrap();
    let response = fixture
        .connect()
        .query("INSERT INTO wire_rule_view VALUES(1/0) RETURNING id");
    let error = fields(&response.iter().find(|message| message.0 == b'E').unwrap().1);
    assert_eq!(error.get(&b'C').unwrap(), "0A000");
    assert_eq!(
        error.get(&b'M').unwrap(),
        "cannot perform INSERT RETURNING on relation \"wire_rule_view\""
    );
    assert_eq!(
        error.get(&b'H').unwrap(),
        "You need an unconditional ON INSERT DO INSTEAD rule with a RETURNING clause."
    );
}

#[test]
fn virtual_generated_function_error_preserves_postgresql_diagnostic_fields() {
    let fixture = Fixture::new();
    fixture.engine.sql("CREATE FUNCTION generated_twice(value integer) RETURNS integer LANGUAGE SQL IMMUTABLE RETURN value*2", &[]).unwrap();
    let mut client = fixture.connect();
    for kind in ["", " VIRTUAL"] {
        let response = client.query(&format!("CREATE TABLE wire_generated(source integer, derived integer GENERATED ALWAYS AS (generated_twice(source)){kind})"));
        let error = fields(&response.iter().find(|message| message.0 == b'E').unwrap().1);
        assert_eq!(error[&b'C'], "0A000");
        assert_eq!(
            error[&b'M'],
            "generation expression uses user-defined function"
        );
        assert_eq!(error[&b'D'], "Virtual generated columns that make use of user-defined functions are not yet supported.");
        assert!(!error.contains_key(&b'H'));
        assert_eq!(response.last().unwrap(), &(b'Z', vec![b'I']));
        assert!(!fixture.engine.has_table("wire_generated").unwrap());
    }
}

#[test]
fn notices_carry_postgresql_severity_and_sqlstate_fields() {
    let fixture = Fixture::new();
    let mut client = fixture.connect();
    let response = client.query(
        "CREATE TABLE wire_notice(a integer); CREATE TABLE IF NOT EXISTS wire_notice(a integer)",
    );
    let notice = fields(&response.iter().find(|message| message.0 == b'N').unwrap().1);
    assert_eq!(notice[&b'S'], "NOTICE");
    assert_eq!(notice[&b'V'], "NOTICE");
    assert_eq!(notice[&b'C'], "42P07");
    assert_eq!(
        notice[&b'M'],
        "relation \"wire_notice\" already exists, skipping"
    );
    let response = client.query("COMMIT");
    let warning = fields(&response.iter().find(|message| message.0 == b'N').unwrap().1);
    assert_eq!(warning[&b'S'], "WARNING");
    assert_eq!(warning[&b'C'], "25P01");
    assert_eq!(warning[&b'M'], "there is no transaction in progress");
    assert_eq!(response.last().unwrap(), &(b'Z', vec![b'I']));
}

#[test]
fn empty_descriptors_differ_from_command_only_results() {
    let fixture = Fixture::new();
    let mut client = fixture.connect();
    for (sql, expected) in [
        ("SELECT FROM (VALUES (1)) AS v", "TDCZ"),
        ("SELECT FROM (VALUES (1)) AS v WHERE false", "TCZ"),
        (
            "CREATE TABLE empty_descriptor AS SELECT 1 AS id WITH NO DATA",
            "CZ",
        ),
        ("CREATE TABLE populated_descriptor AS SELECT 1 AS id", "CZ"),
        ("; -- no query", "IZ"),
    ] {
        let messages = client.query(sql);
        let tags = messages
            .iter()
            .map(|(tag, _)| char::from(*tag))
            .collect::<String>();
        assert_eq!(tags, expected, "{sql}: {messages:?}");
    }
}

fn login_message_tags(startup: &[Message]) -> String {
    let mut messages = startup.iter();
    assert_eq!(messages.next().unwrap().0, b'R');
    let mut tags = String::from("R");
    let mut saw_parameters = false;
    for (tag, _) in messages {
        if *tag == b'S' {
            assert_eq!(tags, "R", "ParameterStatus must precede the backend key");
            saw_parameters = true;
        } else {
            tags.push(char::from(*tag));
        }
    }
    assert_eq!(saw_parameters, tags.contains('K'));
    tags
}

fn assert_login_diagnostic(message: &Message, severity: &str, state: &str, text: &str) {
    let diagnostic = fields(&message.1);
    assert_eq!(diagnostic[&b'S'], severity);
    assert_eq!(diagnostic[&b'C'], state);
    assert_eq!(diagnostic[&b'M'], text);
}

#[test]
fn login_triggers_run_after_the_backend_key_and_before_ready() {
    let fixture = Fixture::new();
    fixture.engine.sql(
        "CREATE ROLE wire_reader LOGIN;
         ALTER ROLE wire_reader SET application_name = 'saved';
         CREATE FUNCTION report_login() RETURNS event_trigger LANGUAGE plpgsql AS $$
           BEGIN
             RAISE NOTICE 'seen %/%/%', session_user, current_user, current_setting('application_name');
             IF current_setting('application_name') = 'denied' THEN RAISE EXCEPTION 'login rejected'; END IF;
           END $$;
         CREATE EVENT TRIGGER report_login ON login EXECUTE FUNCTION report_login()",
        &[],
    ).unwrap();
    let address = fixture.server.local_addr();
    for (user, database, extra, expected, state, message) in [
        (
            "wire_reader",
            "uqa",
            ("options", "-c application_name=option"),
            "RKNZ",
            "",
            "seen wire_reader/wire_reader/wire-test",
        ),
        (
            "wire_reader",
            "uqa",
            ("application_name", "denied"),
            "RKNE",
            "P0001",
            "login rejected",
        ),
        (
            "uqa",
            "uqa",
            ("options", "-c event_triggers=off"),
            "RKZ",
            "",
            "",
        ),
        (
            "wire_reader",
            "uqa",
            ("options", "-c event_triggers=off"),
            "RE",
            "42501",
            "permission denied to set parameter \"event_triggers\"",
        ),
        (
            "wire_reader",
            "uqa",
            ("options", "-c bad_setting=1"),
            "RE",
            "42704",
            "unrecognized configuration parameter \"bad_setting\"",
        ),
        (
            "absent",
            "uqa",
            ("options", "-Q"),
            "RE",
            "28000",
            "role \"absent\" does not exist",
        ),
        (
            "wire_reader",
            "missing",
            ("options", "-Q"),
            "RE",
            "3D000",
            "database \"missing\" does not exist",
        ),
    ] {
        let (mut client, startup) =
            Client::connect_with(address, user, database, 196_608, &[extra]);
        assert_eq!(
            login_message_tags(&startup),
            expected,
            "{user} {database} {extra:?}"
        );
        if expected.contains('N') {
            let notice = startup.iter().find(|(tag, _)| *tag == b'N').unwrap();
            let wanted = if state.is_empty() {
                message
            } else {
                "seen wire_reader/wire_reader/denied"
            };
            assert_login_diagnostic(notice, "NOTICE", "00000", wanted);
        }
        if state.is_empty() {
            let port = client.socket.local_addr().unwrap().port().to_string();
            let response =
                client.query("SELECT client_port FROM pg_stat_activity WHERE pid=pg_backend_pid()");
            assert!(response.iter().all(|(tag, _)| *tag != b'N'));
            assert_eq!(evidence(&response)["results"][0]["rows"], json!([[port]]));
        } else {
            assert_login_diagnostic(startup.last().unwrap(), "FATAL", state, message);
        }
    }
}

#[test]
fn startup_validates_database_and_login_role() {
    let fixture = Fixture::new();
    fixture
        .engine
        .sql(
            "CREATE ROLE wire_reader LOGIN; CREATE ROLE wire_no_login",
            &[],
        )
        .unwrap();
    for (user, database, state, text) in [
        ("missing", "uqa", "28000", "role \"missing\" does not exist"),
        (
            "wire_no_login",
            "uqa",
            "28000",
            "role \"wire_no_login\" is not permitted to log in",
        ),
        (
            "uqa",
            "missing",
            "3D000",
            "database \"missing\" does not exist",
        ),
    ] {
        let (_, response) = Client::connect(fixture.server.local_addr(), user, database, 196_608);
        let (_, error) = response.last().unwrap();
        let diagnostic = fields(error);
        assert_eq!(diagnostic[&b'C'], state);
        assert_eq!(diagnostic[&b'M'], text);
        assert_eq!(diagnostic[&b'S'], "FATAL");
    }
    let (mut reader, response) =
        Client::connect(fixture.server.local_addr(), "wire_reader", "uqa", 196_608);
    assert_eq!(response.last().unwrap().0, b'Z');
    assert_eq!(reader.key.len(), 8);
    let result = evidence(&reader.query("SELECT current_user, session_user"));
    assert_eq!(
        result["results"][0]["rows"],
        json!([["wire_reader", "wire_reader"]])
    );
    let result = evidence(&reader.query("SET ROLE uqa"));
    assert_eq!(result["error"]["sqlstate"], "42501");
    fixture
        .engine
        .sql("REVOKE CONNECT ON DATABASE uqa FROM PUBLIC", &[])
        .unwrap();
    let (_, response) = Client::connect(fixture.server.local_addr(), "wire_reader", "uqa", 196_610);
    assert_eq!(fields(&response.last().unwrap().1)[&b'C'], "42501");
}

#[test]
fn sessions_preserve_transactions_and_rollback_on_disconnect() {
    let fixture = Fixture::new();
    let mut first = fixture.connect();
    let mut second = fixture.connect();
    first.query("CREATE TABLE wire_state (id integer PRIMARY KEY)");
    let result = first.query("BEGIN; INSERT INTO wire_state VALUES (1)");
    assert_eq!(result.last().unwrap().1, b"T");
    assert_eq!(
        evidence(&second.query("SELECT * FROM wire_state"))["results"][0]["rows"],
        json!([])
    );
    let failed = first.query("SELECT missing FROM wire_state");
    assert_eq!(failed.last().unwrap().1, b"E");
    let failed = first.query("SELECT 1");
    assert_eq!(evidence(&failed)["error"]["sqlstate"], "25P02");
    let rolled_back = first.query("COMMIT");
    assert_eq!(evidence(&rolled_back)["command_tags"], json!(["ROLLBACK"]));
    assert_eq!(rolled_back.last().unwrap().1, b"I");
    first.query("BEGIN; INSERT INTO wire_state VALUES (2)");
    drop(first);
    second.query("INSERT INTO wire_state VALUES (2)");
    assert_eq!(
        evidence(&second.query("SELECT * FROM wire_state"))["results"][0]["rows"],
        json!([["2"]])
    );
}

#[test]
fn notifications_arrive_on_an_idle_connection() {
    let fixture = Fixture::new();
    let mut listener = fixture.connect();
    let mut sender = fixture.connect();
    listener.query("LISTEN wire_channel");
    sender.query("NOTIFY wire_channel, 'payload'");
    let (tag, payload) = listener.receive();
    assert_eq!(tag, b'A');
    assert_eq!(&payload[4..], b"wire_channel\0payload\0");
    assert_eq!(&payload[..4], &sender.key[..4]);
}

#[test]
fn cancellation_uses_the_session_key_and_recovers() {
    let fixture = Fixture::new();
    let (started, seen) = mpsc::sync_channel(1);
    let started = Arc::new(started);
    fixture
        .engine
        .register_scalar_function_with_options(
            "wire_started",
            SQLFunctionOptions::read_only(SQLFunctionVolatility::Volatile),
            move |_args: &[uqa_core::Value]| {
                let _ = started.try_send(());
                Ok(uqa_core::Value::Int(1))
            },
        )
        .unwrap();
    let mut client = fixture.connect();
    assert_eq!(client.key.len(), 36);
    client.send(
        b'Q',
        b"SELECT * FROM generate_series(wire_started()::integer,1000000000)\0",
    );
    seen.recv_timeout(Duration::from_secs(10)).unwrap();
    let mut cancellation = TcpStream::connect(fixture.server.local_addr()).unwrap();
    cancellation
        .write_all(&((client.key.len() + 8) as i32).to_be_bytes())
        .unwrap();
    cancellation
        .write_all(&80_877_102_i32.to_be_bytes())
        .unwrap();
    cancellation.write_all(&client.key).unwrap();
    drop(cancellation);
    let result = client.finish_query();
    assert_eq!(evidence(&result)["error"]["sqlstate"], "57014");
    assert_eq!(result.last().unwrap().1, b"I");
    assert_eq!(
        evidence(&client.query("SELECT 42"))["results"][0]["rows"],
        json!([["42"]])
    );
}

fn parameter_statuses(
    messages: &[super::client::Message],
) -> std::collections::BTreeMap<String, String> {
    messages
        .iter()
        .filter(|(tag, _)| *tag == b'S')
        .map(|(_, body)| {
            let mut body = body.as_slice();
            let name = super::client::read_string(&mut body);
            let value = super::client::read_string(&mut body);
            (name, value)
        })
        .collect()
}

#[test]
fn startup_reports_every_reported_parameter_and_reset_restores_client_settings() {
    let fixture = Fixture::new();
    let (mut client, startup) = Client::connect(fixture.server.local_addr(), "uqa", "uqa", 196_610);
    let reported = parameter_statuses(&startup);
    assert_eq!(
        reported.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "DateStyle",
            "IntervalStyle",
            "TimeZone",
            "application_name",
            "client_encoding",
            "default_transaction_read_only",
            "in_hot_standby",
            "integer_datetimes",
            "is_superuser",
            "scram_iterations",
            "search_path",
            "server_encoding",
            "server_version",
            "session_authorization",
            "standard_conforming_strings",
        ]
    );
    assert_eq!(reported["IntervalStyle"], "postgres");
    assert_eq!(reported["application_name"], "wire-test");
    assert_eq!(reported["is_superuser"], "on");
    assert_eq!(reported["scram_iterations"], "4096");
    let changed = parameter_statuses(&client.query("SET scram_iterations = 8192"));
    assert_eq!(changed["scram_iterations"], "8192");
    assert_eq!(reported["search_path"], "\"$user\", public");
    assert_eq!(reported["session_authorization"], "uqa");
    let changed = parameter_statuses(&client.query("SET IntervalStyle = iso_8601"));
    assert_eq!(changed["IntervalStyle"], "iso_8601");
    assert_eq!(
        evidence(&client.query("SELECT interval '1 day'"))["results"][0]["rows"],
        json!([["P1D"]])
    );
    client.query("BEGIN");
    let local = parameter_statuses(&client.query("SET LOCAL IntervalStyle = postgres_verbose"));
    assert_eq!(local["IntervalStyle"], "postgres_verbose");
    assert_eq!(
        evidence(&client.query("SELECT interval '1 day'"))["results"][0]["rows"],
        json!([["@ 1 day"]])
    );
    let rollback = parameter_statuses(&client.query("ROLLBACK"));
    assert_eq!(rollback["IntervalStyle"], "iso_8601");
    assert_eq!(
        evidence(&client.query("SELECT interval '1 day'"))["results"][0]["rows"],
        json!([["P1D"]])
    );
    let reset = parameter_statuses(&client.query("RESET IntervalStyle"));
    assert_eq!(reset["IntervalStyle"], "postgres");
    assert_eq!(
        evidence(&client.query("SELECT interval '1 day'"))["results"][0]["rows"],
        json!([["1 day"]])
    );
    let changed =
        parameter_statuses(&client.query("SET search_path = app; SET application_name = 'other'"));
    assert_eq!(changed["search_path"], "app");
    assert_eq!(changed["application_name"], "other");
    let reset = parameter_statuses(&client.query("RESET application_name"));
    assert_eq!(reset["application_name"], "wire-test");
    let response = client.query("SELECT source FROM pg_settings WHERE name = 'application_name'");
    assert_eq!(
        evidence(&response)["results"][0]["rows"],
        json!([["client"]])
    );
}

#[test]
fn a_startup_idle_session_timeout_terminates_the_connection_at_fatal() {
    let fixture = Fixture::new();
    let (mut client, startup) = Client::connect_with(
        fixture.server.local_addr(),
        "uqa",
        "uqa",
        196_610,
        &[("options", "-c idle_session_timeout=100")],
    );
    assert_eq!(startup.last().map(|message| message.0), Some(b'Z'));
    let (tag, body) = client.receive();
    assert_eq!(tag, b'E');
    let fields = fields(&body);
    assert_eq!(fields[&b'S'], "FATAL");
    assert_eq!(fields[&b'C'], "57P05");
    assert_eq!(
        fields[&b'M'],
        "terminating connection due to idle-session timeout"
    );
    assert!(client.try_receive().is_err());
}

#[test]
fn object_names_reach_error_and_notice_fields_over_tcp() {
    let fixture = Fixture::new();
    let mut client = fixture.connect();
    for (level, tag) in [("EXCEPTION", b'E'), ("WARNING", b'N')] {
        let response=client.query(&format!("DO $$ BEGIN RAISE {level} USING MESSAGE='report', ERRCODE='23514', COLUMN='odd.name', SCHEMA='S', DATATYPE='t.name', TABLE='T', CONSTRAINT='check'; END$$"));
        let report = fields(&response.iter().find(|message| message.0 == tag).unwrap().1);
        for (field, expected) in [
            (b'M', "report"),
            (b'C', "23514"),
            (b's', "S"),
            (b't', "T"),
            (b'c', "odd.name"),
            (b'd', "t.name"),
            (b'n', "check"),
        ] {
            assert_eq!(report[&field], expected);
        }
        assert_eq!(response.last().unwrap(), &(b'Z', vec![b'I']));
    }
    client
        .query("CREATE TABLE refs (i int CONSTRAINT pk PRIMARY KEY); INSERT INTO refs VALUES (1)");
    let response = client.query("INSERT INTO refs VALUES (1)");
    let report = fields(&response.iter().find(|message| message.0 == b'E').unwrap().1);
    assert_eq!(report[&b's'], "public");
    assert_eq!(report[&b't'], "refs");
    assert_eq!(report[&b'n'], "pk");
    assert!(!report.contains_key(&b'c'));
    assert!(!report.contains_key(&b'd'));
}
