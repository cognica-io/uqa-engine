//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A registered update script replaces both the physical type and its index.
//! The two format validators are deliberately incompatible.
use super::{
    compare_live_and_restored, deployment, execute, host_package, Arc, AtomicUsize, ByteOutput,
    DatabaseStartup, NonZeroU32, Provider, TextOutput, TypeCodec, TypeContext, TypeResult,
};
use crate::{extensions::TypeError, Engine};
use uqa_core::Value;

const INSTALL: &str = "
    CREATE TYPE item;
    CREATE FUNCTION read_item(cstring) RETURNS item AS 'MODULE_PATHNAME', 'read_text' LANGUAGE C IMMUTABLE STRICT;
    CREATE FUNCTION show_item(item) RETURNS cstring AS 'MODULE_PATHNAME', 'write_text' LANGUAGE C IMMUTABLE STRICT;
    CREATE TYPE item(INPUT=read_item, OUTPUT=show_item, INTERNALLENGTH=variable);
    CREATE TABLE inventory(id integer PRIMARY KEY, v item);
    CREATE UNIQUE INDEX current_label ON inventory ((v::text));";

const UPGRADE: &str = "
    ALTER TYPE item RENAME TO old_item;
    CREATE TYPE item;
    CREATE FUNCTION new_item(cstring) RETURNS item AS 'MODULE_PATHNAME', 'other_input' LANGUAGE C IMMUTABLE STRICT;
    CREATE FUNCTION show_new(item) RETURNS cstring AS 'MODULE_PATHNAME', 'other_output' LANGUAGE C IMMUTABLE STRICT;
    CREATE TYPE item(INPUT=new_item, OUTPUT=show_new, INTERNALLENGTH=variable);
    DROP INDEX current_label;
    ALTER TABLE inventory ALTER COLUMN v TYPE item USING (v::text)::item;
    CREATE UNIQUE INDEX current_label ON inventory ((v::text));";
const APPLY: &str = "ALTER EXTENSION host_values UPDATE TO 'b'";

struct Framed;
impl TypeCodec for Framed {
    fn validate(&self, ctx: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        let payload = bytes
            .strip_prefix(&ctx.storage.format.get().to_be_bytes())
            .ok_or(TypeError::Invalid("format marker"))?;
        std::str::from_utf8(payload).map_err(|_| TypeError::Invalid("encoding"))?;
        Ok(())
    }
    fn input(&self, ctx: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        if !text.is_ascii() {
            return Err(TypeError::Invalid("ASCII only"));
        }
        out.write(&ctx.storage.format.get().to_be_bytes())?;
        out.write(text.to_ascii_lowercase().as_bytes())
    }
    fn output(&self, ctx: &TypeContext<'_>, bytes: &[u8], out: &mut TextOutput) -> TypeResult<()> {
        self.validate(ctx, bytes)?;
        out.write(std::str::from_utf8(&bytes[std::mem::size_of::<u32>()..]).unwrap())
    }
}

fn configured() -> DatabaseStartup {
    let mut ext = host_package("source", "1");
    let target = &mut ext.types[1];
    target.semantic_revision = "folded".to_owned();
    target.domain = "lowercase ASCII".to_owned();
    target.writable = NonZeroU32::new(2).unwrap();
    target.formats[0].number = target.writable;
    ext.versions[0].install = Some(INSTALL.replace("MODULE_PATHNAME", super::PACKAGE));
    ext.updates[0].sql = UPGRADE.replace("MODULE_PATHNAME", super::PACKAGE);
    deployment(ext, b"migration", &Arc::new(AtomicUsize::default()), Framed)
}

fn observe(db: &Engine) -> Vec<uqa_sql::ResultRow> {
    execute(db,"SELECT id, v::text AS label, pg_typeof(v)::text AS kind, (SELECT extversion FROM pg_extension WHERE extname='host_values') AS version FROM inventory ORDER BY id")
}

fn populate(db: &Engine) {
    execute(db, "CREATE EXTENSION host_values");
    execute(
        db,
        "INSERT INTO inventory VALUES (1,'FIRST'), (2,'Blue'), (3,NULL)",
    );
}

#[rstest::rstest]
fn format_upgrade_is_atomic_across_restore(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            populate(&db);
            (db, ())
        },
        |db| {
            let original = observe(db);
            execute(db, "BEGIN");
            execute(db, APPLY);
            assert_eq!(observe(db)[0]["label"], Value::Str("first".into()));
            execute(db, "ROLLBACK");
            assert_eq!(observe(db), original);
            execute(db, APPLY);
            super::super::fails(db, "INSERT INTO inventory VALUES(4,'BLUE')", "23505");
        },
        |db, _| observe(db),
    );
    for (source, target) in before.iter().zip(&after) {
        assert_eq!(source["kind"], Value::Str("item".into()));
        assert_eq!(target["kind"], source["kind"]);
        assert_eq!(source["version"], Value::Str("a".into()));
        assert_eq!(target["version"], Value::Str("b".into()));
    }
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 3);
    assert_eq!(before[0]["label"], Value::Str("FIRST".into()));
    assert_eq!(after[0]["label"], Value::Str("first".into()));
    assert_eq!(after[1]["label"], Value::Str("blue".into()));
    assert_eq!(after[2]["label"], Value::Null);
}

#[rstest::rstest]
#[case("사과", "22P02")]
#[case("blue", "23505")]
fn failed_conversion_or_unique_rebuild_keeps_the_source(
    #[case] extra: &str,
    #[case] code: &str,
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = provider.open_with_startup(&path, configured());
    populate(&db);
    execute(&db, &format!("INSERT INTO inventory VALUES(4,'{extra}')"));
    let original = observe(&db);
    super::super::fails(&db, APPLY, code);
    assert_eq!(observe(&db), original);
    let db = if matches!(provider, Provider::Memory) {
        db
    } else {
        drop(db);
        let reopened = provider.open_with_startup(&path, configured());
        assert_eq!(observe(&reopened), original);
        reopened
    };
    super::super::fails(&db, "INSERT INTO inventory VALUES (5,'Blue')", "23505");
    execute(&db, "DELETE FROM inventory WHERE id=4");
    execute(&db, APPLY);
    assert_eq!(observe(&db)[1]["label"], Value::Str("blue".into()));
}
