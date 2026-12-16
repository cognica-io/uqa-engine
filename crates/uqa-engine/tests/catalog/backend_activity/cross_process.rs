//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A separate SQL process owns its login, transaction, cursor and native lock requests.

use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use uqa_core::Value;
use uqa_engine::Engine;
use uqa_sql::SQLParam;

#[path = "cross_process/active_io.rs"]
mod active_io;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
#[path = "cross_process/base_backup.rs"]
mod base_backup;
#[path = "cross_process/comparison.rs"]
mod comparison;
#[path = "cross_process/copy_progress.rs"]
mod copy_progress;
#[path = "cross_process/prepared_transactions.rs"]
mod prepared_transactions;
#[path = "cross_process/wal_activity.rs"]
mod wal_activity;

const DATABASE: &str = "UQA_TEST_ACTIVITY_DATABASE";
const PROVIDER: &str = "UQA_TEST_ACTIVITY_PROVIDER";
const ENCRYPTED: &str = "UQA_TEST_ACTIVITY_ENCRYPTED";
const KEY: &str = "private-backend-activity-test-key";
const SLEEP: &str = "DO $$ BEGIN PERFORM set_config('application_name','remote scoped application',true); PERFORM pg_sleep(60); END $$";
const STATUS: &str = "SELECT usename,application_name,state,query,wait_event,backend_xid,backend_xmin,client_port FROM pg_stat_activity WHERE pid=$1::integer";

fn open_database(provider: usize, database: &Path, encrypted: bool) -> Engine {
    if encrypted {
        Engine::open_encrypted(database, KEY).unwrap()
    } else {
        crate::open_test_provider(provider, database)
    }
}

fn next_command() -> Option<String> {
    let mut line = String::new();
    (std::io::stdin().read_line(&mut line).unwrap() != 0).then(|| line.trim_end().to_owned())
}

#[test]
#[ignore = "started by the cross-process activity test"]
fn activity_client_process() {
    let database = std::path::PathBuf::from(std::env::var_os(DATABASE).unwrap());
    let provider = std::env::var(PROVIDER).unwrap().parse().unwrap();
    let owner = open_database(
        provider,
        &database,
        std::env::var(ENCRYPTED).unwrap().parse().unwrap(),
    );
    let peer = owner
        .new_session_for_connection("reporter", super::client_transport())
        .unwrap();
    peer.set_client_parameter("application_name", "remote activity client")
        .unwrap();
    let started = database.with_extension("starting");
    let ready = database.with_extension("ready");
    std::fs::write(&started, peer.backend_process_id().to_string()).unwrap();
    std::fs::rename(started, ready).unwrap();
    while let Some(command) = next_command() {
        match command.as_str() {
            "reserve_magnitude" => comparison::reserve(&peer, &database),
            "commit_magnitude" => {
                peer.sql("COMMIT", &[]).unwrap();
            }
            "wal" => wal_activity::observe(&owner, &database),
            "read" => active_io::read_in_peer(&peer, &database),
            "copy" => copy_progress::copy_in_peer(&peer, &database),
            #[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
            "base_backup" => base_backup::capture_in_peer(&owner, &database),
            "sleep" => {
                let cancellation = peer.cancellation_token();
                let controller = std::thread::spawn(move || {
                    assert_eq!(next_command().as_deref(), Some("cancel"));
                    cancellation.cancel();
                });
                let error = peer.sql(SLEEP, &[]).unwrap_err();
                controller.join().unwrap();
                assert_eq!(error.sqlstate(), Some("57014"));
                peer.reset_cancellation();
                std::fs::write(database.with_extension("awake"), []).unwrap();
            }
            "lock" => {
                for sql in [
                    "CREATE TEMP TABLE remote_work(id integer)",
                    "BEGIN",
                    "DECLARE held CURSOR FOR SELECT 1",
                    "INSERT INTO remote_work VALUES (1)",
                    "LOCK TABLE activity_gate IN ACCESS EXCLUSIVE MODE",
                    "ROLLBACK",
                ] {
                    peer.sql(sql, &[]).unwrap();
                }
                std::fs::write(database.with_extension("released"), []).unwrap();
            }
            "apply_origin" => {
                owner
                    .sql(
                        "SELECT pg_replication_origin_session_setup('cross_process_feed');
                     SELECT pg_replication_origin_xact_setup('9/B',now());
                     INSERT INTO received VALUES (7)",
                        &[],
                    )
                    .unwrap();
                std::fs::write(database.with_extension("applied"), []).unwrap();
            }
            "wait_row" | "wait_relation" => {
                prepared_transactions::wait_in_peer(&peer, &command, &database);
            }
            "prepare" | "inspect" | "finish" => {
                prepared_transactions::in_peer(&owner, &command, &database);
            }
            "exit" => return,
            unexpected => panic!("unknown child command {unexpected}"),
        }
    }
}

struct Client(Child);

impl Client {
    fn start(provider: usize, database: &Path, encrypted: bool) -> Self {
        let (_, module) = module_path!().split_once("::").unwrap();
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "--nocapture",
                    &format!("{module}::activity_client_process"),
                ])
                .env(DATABASE, database)
                .env(PROVIDER, provider.to_string())
                .env(ENCRYPTED, encrypted.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn wait_for(&mut self, path: &Path) {
        let deadline = Instant::now() + crate::waits::COMPLETION;
        while !path.exists() {
            assert!(
                self.0.try_wait().unwrap().is_none(),
                "child exited before {}",
                path.display()
            );
            assert!(
                Instant::now() < deadline,
                "child did not publish {}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn finish(mut self, crash: bool) {
        if crash {
            self.0.kill().unwrap();
        } else {
            self.command("exit");
        }
        assert_eq!(self.0.wait().unwrap().success(), !crash);
    }

    fn command(&mut self, command: &str) {
        writeln!(self.0.stdin.as_mut().unwrap(), "{command}").unwrap();
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[rstest::rstest]
#[case::sqlite_native(1, false, false)]
#[case::sqlite_kv(2, false, true)]
#[case::encrypted_sqlite(1, true, true)]
fn observes_a_remote_backend_through_commit_disconnect_and_crash(
    #[case] provider: usize,
    #[case] encrypted: bool,
    #[case] crash: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("activity.db");
    let observer = open_database(provider, &database, encrypted);
    observer.sql("CREATE ROLE reporter LOGIN; CREATE ROLE limited LOGIN; CREATE TABLE activity_gate(id integer); GRANT ALL ON activity_gate TO reporter", &[]).unwrap();
    let mut client = Client::start(provider, &database, encrypted);
    client.wait_for(&database.with_extension("ready"));
    let pid: i64 = std::fs::read_to_string(database.with_extension("ready"))
        .unwrap()
        .parse()
        .unwrap();
    let param = [SQLParam::Scalar(Value::Int(pid))];
    let view = |engine: &Engine| engine.sql(STATUS, &param).unwrap().rows;
    observer.sql("BEGIN", &[]).unwrap();
    let idle = view(&observer);
    assert_eq!(
        idle.len(),
        1,
        "the database must expose a login owned by another process"
    );
    assert_eq!(idle[0]["usename"], Value::Str("reporter".into()));
    assert_eq!(
        idle[0]["application_name"],
        Value::Str("remote activity client".into())
    );
    assert_eq!(idle[0]["wait_event"], Value::Str("ClientRead".into()));
    assert_eq!(idle[0]["client_port"], Value::Int(4242));
    check_remote_privileges(&observer, &param);
    client.command("sleep");
    let sleeping = wait_for_event(&observer, &param, "PgSleep");
    assert_eq!(sleeping["query"], idle[0]["query"]);
    observer
        .sql("SELECT pg_stat_clear_snapshot()", &[])
        .unwrap();
    let sleeping = &view(&observer)[0];
    assert_eq!(sleeping["query"], Value::Str(SLEEP.into()));
    assert_eq!(
        sleeping["application_name"],
        Value::Str("remote scoped application".into())
    );
    if encrypted {
        uqa_storage::test_support::assert_no_plaintext(
            &database,
            &[
                KEY,
                SLEEP,
                "remote scoped application",
                "CN=reporter",
                "reporter@EXAMPLE",
            ],
        );
    }
    client.command("cancel");
    client.wait_for(&database.with_extension("awake"));
    observer.sql("COMMIT; BEGIN", &[]).unwrap();
    let idle = view(&observer);
    assert_eq!(
        idle[0]["application_name"],
        Value::Str("remote activity client".into())
    );
    let holder = observer.new_session().unwrap();
    holder
        .sql("BEGIN; LOCK TABLE activity_gate IN ACCESS SHARE MODE", &[])
        .unwrap();
    client.command("lock");
    let locked = wait_for_event(&observer, &param, "relation");
    assert_eq!(locked["state"], idle[0]["state"]);
    observer
        .sql("SELECT pg_stat_clear_snapshot()", &[])
        .unwrap();
    let waiting = &view(&observer)[0];
    assert_eq!(waiting["state"], Value::Str("active".into()));
    assert_eq!(
        waiting["query"],
        Value::Str("LOCK TABLE activity_gate IN ACCESS EXCLUSIVE MODE".into())
    );
    assert!(matches!(waiting["backend_xid"], Value::Int(_)));
    assert!(matches!(waiting["backend_xmin"], Value::Int(_)));
    holder.sql("ROLLBACK", &[]).unwrap();
    client.wait_for(&database.with_extension("released"));
    let completed = &view(&observer)[0];
    assert_eq!(completed["state"], waiting["state"]);
    assert_eq!(completed["wait_event"], Value::Str("ClientRead".into()));
    observer.sql("COMMIT; BEGIN", &[]).unwrap();
    let ended = &view(&observer)[0];
    assert_eq!(ended["backend_xid"], Value::Null);
    assert_eq!(ended["backend_xmin"], Value::Null);
    client.finish(crash);
    let departed = &view(&observer)[0];
    assert_eq!(departed["query"], ended["query"]);
    assert_eq!(departed["wait_event"], Value::Null);
    observer.sql("COMMIT", &[]).unwrap();
    assert!(view(&observer).is_empty());
}

#[rstest::rstest]
#[case::sqlite_native(1, false)]
#[case::sqlite_kv(2, false)]
#[case::encrypted_sqlite(1, true)]
fn replication_origin_claim_ends_with_its_backend_but_committed_progress_survives(
    #[case] provider: usize,
    #[case] encrypted: bool,
    #[values(false, true)] crash: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("origin.db");
    let db = open_database(provider, &database, encrypted);
    db.sql(
        "CREATE ROLE reporter LOGIN;
         CREATE TABLE received (id int);
         SELECT pg_replication_origin_create('cross_process_feed')",
        &[],
    )
    .unwrap();
    let mut client = Client::start(provider, &database, encrypted);
    client.wait_for(&database.with_extension("ready"));
    client.command("apply_origin");
    client.wait_for(&database.with_extension("applied"));

    let attach = "SELECT pg_replication_origin_session_setup('cross_process_feed')";
    let error = db.sql(attach, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("55006"), "{error}");
    let progress = |engine: &Engine| {
        engine
            .sql(
                "SELECT local_lsn FROM pg_replication_origin_status
             WHERE external_id='cross_process_feed' AND remote_lsn='9/B'
             AND local_lsn>'0/0' AND (SELECT count(*) FROM received WHERE id=7)=1",
                &[],
            )
            .unwrap()
            .rows
    };
    let before = progress(&db);
    assert_eq!(before.len(), 1);
    client.finish(crash);
    db.sql(attach, &[]).unwrap();
    assert_eq!(progress(&db), before);
    db.sql(
        "SELECT pg_replication_origin_session_reset();
            SELECT pg_replication_origin_drop('cross_process_feed')",
        &[],
    )
    .unwrap();
    assert!(progress(&db).is_empty());
}

fn check_remote_privileges(observer: &Engine, param: &[SQLParam]) {
    let limited = observer.new_session_for_user("limited").unwrap();
    assert_eq!(
        limited.sql(STATUS, param).unwrap().rows[0]["query"],
        Value::Str("<insufficient privilege>".into())
    );
    let ssl = "SELECT cipher FROM pg_stat_ssl WHERE pid=$1::integer";
    let gss = "SELECT principal FROM pg_stat_gssapi WHERE pid=$1::integer";
    assert!(limited.sql(ssl, param).unwrap().rows.is_empty());
    assert!(limited.sql(gss, param).unwrap().rows.is_empty());
    assert_eq!(
        observer.sql(ssl, param).unwrap().rows[0]["cipher"],
        Value::Str("TLS_AES_256_GCM_SHA384".into())
    );
    assert_eq!(
        observer.sql(gss, param).unwrap().rows[0]["principal"],
        Value::Str("reporter@EXAMPLE".into())
    );
}

pub(in crate::catalog) fn wait_for_event(
    observer: &Engine,
    params: &[SQLParam],
    event: &str,
) -> uqa_sql::ResultRow {
    let deadline = Instant::now() + crate::waits::COMPLETION;
    loop {
        let row = observer.sql(STATUS, params).unwrap().rows.remove(0);
        if row["wait_event"] == Value::Str(event.into()) {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "backend did not enter {event}: {row:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
