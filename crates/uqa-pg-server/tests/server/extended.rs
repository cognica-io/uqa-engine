//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Type-aware Parse, Describe, Bind and Execute over a real TCP connection.

use super::client::{evidence, fields, read_i16, read_i32, read_string, Client, Fixture, Message};
use std::num::NonZeroU32;
use uqa_engine::{
    extensions::{
        ArtifactIdentity, ByteOutput, Deployment, ExtensionRegistryBuilder, PackageManifest,
        RegistryLimits, SQLExtension, TextOutput, TypeCodec, TypeContext, TypeError, TypeExport,
        TypeExportKey, TypeFormat, TypeIO, TypeImplementation, TypeLimits, TypeResult,
    },
    DatabaseStartup,
};

const PACKAGE: &str = "org.example.network";
const MAX: u32 = 256;
const TYPE: TypeExportKey = TypeExportKey(NonZeroU32::MIN);
const PREFIX: &[u8] = &[0xfe, 0];
struct Label;
impl TypeCodec for Label {
    fn validate(&self, _: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        std::str::from_utf8(bytes).map_err(|_| TypeError::Invalid("invalid label"))?;
        Ok(())
    }
    fn input(&self, _: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        out.write(text.as_bytes())
    }
    fn output(&self, _: &TypeContext<'_>, bytes: &[u8], out: &mut TextOutput) -> TypeResult<()> {
        out.write(std::str::from_utf8(bytes).unwrap())
    }
}

fn startup(binary: bool) -> DatabaseStartup {
    let mut install=String::from("
        CREATE TYPE label;
        CREATE FUNCTION label_in(cstring) RETURNS label AS 'MODULE_PATHNAME','input' LANGUAGE C IMMUTABLE STRICT;
        CREATE FUNCTION label_out(label) RETURNS cstring AS 'MODULE_PATHNAME','output' LANGUAGE C IMMUTABLE STRICT;");
    let mut implementation = TypeImplementation::new(Label);
    if binary {
        install.push_str("
            CREATE FUNCTION label_recv(internal) RETURNS label AS 'MODULE_PATHNAME','receive' LANGUAGE C IMMUTABLE STRICT;
            CREATE FUNCTION label_send(label) RETURNS bytea AS 'MODULE_PATHNAME','send' LANGUAGE C IMMUTABLE STRICT;");
        implementation = implementation
            .with_receive(|_, bytes, out| {
                out.write(
                    bytes
                        .strip_prefix(PREFIX)
                        .ok_or(TypeError::Invalid("missing prefix"))?,
                )
            })
            .with_send(|_, bytes, out| {
                out.write(PREFIX)?;
                out.write(bytes)
            });
    }
    install.push_str("CREATE TYPE label(INPUT=label_in,OUTPUT=label_out,INTERNALLENGTH=VARIABLE,STORAGE=extended");
    if binary {
        install.push_str(",RECEIVE=label_recv,SEND=label_send");
    }
    install.push_str(");");
    let mut extension = SQLExtension::new("labels", "1", install);
    extension.control.module_pathname = Some(PACKAGE.into());
    extension.types.push(TypeExport {
        id: TYPE,
        semantic_revision: "1".into(),
        domain: "UTF-8".into(),
        formats: vec![TypeFormat {
            number: NonZeroU32::MIN,
            maximum_bytes: MAX,
        }],
        writable: NonZeroU32::MIN,
        io: TypeIO {
            input: "input".into(),
            output: "output".into(),
            receive: binary.then(|| "receive".into()),
            send: binary.then(|| "send".into()),
        },
        limits: TypeLimits {
            memory_bytes: NonZeroU32::new(64 * 1024).unwrap(),
            text_bytes: MAX,
            binary_bytes: binary.then_some(MAX + PREFIX.len() as u32),
        },
    });
    let manifest = PackageManifest::new(PACKAGE, "1", vec![extension]);
    let digest = manifest
        .clone()
        .canonical_digest(RegistryLimits::default())
        .unwrap();
    let deployment = Deployment::new(
        PACKAGE,
        ArtifactIdentity::from_bytes(digest, include_bytes!("extended.rs")),
    )
    .with_type(TYPE, implementation)
    .unwrap();
    let registry = ExtensionRegistryBuilder::default()
        .register(manifest)
        .unwrap()
        .deploy(deployment)
        .unwrap()
        .seal()
        .unwrap();
    DatabaseStartup::default().with_extensions(registry)
}

fn setup(binary: bool) -> (Fixture, Client, u32, u32) {
    let fixture = Fixture::with_startup(startup(binary));
    let mut client = fixture.connect();
    for sql in [
        "CREATE EXTENSION labels",
        "CREATE TABLE labels_saved(value label)",
        "CREATE TYPE label_pair AS (name label, number int)",
    ] {
        let result = evidence(&client.query(sql));
        assert!(result["error"].is_null(), "{sql}: {result}");
    }
    let (ty, array) = oids(&mut client, "label");
    (fixture, client, ty, array)
}

fn oids(client: &mut Client, name: &str) -> (u32, u32) {
    let result = evidence(&client.query(&format!(
        "SELECT oid,typarray FROM pg_type WHERE typname='{name}'"
    )));
    let row = &result["results"][0]["rows"][0];
    let id = |index: usize| row[index].as_str().unwrap().parse().unwrap();
    (id(0), id(1))
}

fn parse(client: &mut Client, name: &str, sql: &str, types: &[u32]) {
    let mut payload = format!("{name}\0{sql}\0").into_bytes();
    payload.extend((types.len() as i16).to_be_bytes());
    payload.extend(types.iter().flat_map(|oid| oid.to_be_bytes()));
    client.send(b'P', &payload);
}

fn append_field(payload: &mut Vec<u8>, bytes: Option<&[u8]>) {
    payload.extend(bytes.map_or(-1_i32, |b| b.len() as i32).to_be_bytes());
    if let Some(bytes) = bytes {
        payload.extend(bytes);
    }
}

fn bind(
    client: &mut Client,
    portal: &str,
    name: &str,
    params: &[(i16, Option<&[u8]>)],
    formats: &[i16],
) {
    let mut payload = format!("{portal}\0{name}\0").into_bytes();
    let size = (params.len() as i16).to_be_bytes();
    payload.extend(size);
    payload.extend(params.iter().flat_map(|(code, _)| code.to_be_bytes()));
    payload.extend(size);
    for (_, bytes) in params {
        append_field(&mut payload, *bytes);
    }
    payload.extend((formats.len() as i16).to_be_bytes());
    payload.extend(formats.iter().flat_map(|code| code.to_be_bytes()));
    client.send(b'B', &payload);
}

fn execute(client: &mut Client, portal: &str, limit: i32) {
    let mut payload = format!("{portal}\0").into_bytes();
    payload.extend(limit.to_be_bytes());
    client.send(b'E', &payload);
}

fn sync(client: &mut Client) -> Vec<Message> {
    client.send(b'S', &[]);
    client.finish_query()
}

fn tags(messages: &[Message], expected: &[u8]) {
    let actual: Vec<_> = messages.iter().map(|m| m.0).collect();
    let diagnostic = messages.iter().find(|m| m.0 == b'E').map(|m| fields(&m.1));
    assert_eq!(actual, expected, "{diagnostic:?}");
}

fn types(mut data: &[u8]) -> Vec<(u32, i16)> {
    let result = (0..read_i16(&mut data))
        .map(|_| {
            read_string(&mut data);
            read_i32(&mut data);
            read_i16(&mut data);
            let ty = read_i32(&mut data) as u32;
            read_i16(&mut data);
            read_i32(&mut data);
            (ty, read_i16(&mut data))
        })
        .collect();
    assert!(data.is_empty());
    result
}

fn row(values: &[Option<&[u8]>]) -> Vec<u8> {
    let mut bytes = (values.len() as i16).to_be_bytes().to_vec();
    for value in values {
        append_field(&mut bytes, *value);
    }
    bytes
}

#[test]
fn declared_oids_and_formats_survive_statement_close() {
    let (_fixture, mut client, oid, _) = setup(true);
    let bytes = [PREFIX, "가".as_bytes()].concat();
    parse(
        &mut client,
        "p",
        "SELECT $1 AS a, $2 AS b, $1 AS c, $3 AS d",
        &[oid, oid, oid],
    );
    client.send(b'D', b"Sp\0");
    bind(
        &mut client,
        "q",
        "p",
        &[(1, Some(&bytes)), (0, Some(b"abc")), (1, None)],
        &[0, 1, 1, 1],
    );
    client.send(b'D', b"Pq\0");
    client.send(b'C', b"Sp\0");
    execute(&mut client, "q", 0);
    let r = sync(&mut client);
    tags(&r, b"1tT2T3DCZ");
    let mut desc = r[1].1.as_slice();
    assert_eq!(read_i16(&mut desc), 3);
    for _ in 0..3 {
        assert_eq!(read_i32(&mut desc) as u32, oid);
    }
    assert_eq!(types(&r[2].1), [(oid, 0); 4]);
    assert_eq!(types(&r[4].1), [(oid, 0), (oid, 1), (oid, 1), (oid, 1)]);
    assert_eq!(
        r[6].1,
        row(&[
            Some("가".as_bytes()),
            Some(b"\xfe\0abc"),
            Some(&bytes),
            None
        ])
    );
    assert_eq!(r.last().unwrap().1, b"I");
    execute(&mut client, "q", 0);
    let error = sync(&mut client);
    tags(&error, b"EZ");
    assert_eq!(fields(&error[0].1)[&b'C'], "34000");
}

fn array(oid: u32) -> Vec<u8> {
    let mut bytes: Vec<_> = [1, 1, oid as i32, 3, -4]
        .into_iter()
        .flat_map(i32::to_be_bytes)
        .collect();
    append_field(&mut bytes, Some(b"\xfe\0a"));
    append_field(&mut bytes, None);
    append_field(&mut bytes, Some(b"\xfe\0b"));
    bytes
}

fn record(oid: u32) -> Vec<u8> {
    let mut bytes = 2_i32.to_be_bytes().to_vec();
    bytes.extend(oid.to_be_bytes());
    append_field(&mut bytes, Some(b"\xfe\0xy"));
    let integer =
        uqa_sql::catalog::type_metadata::pg_type_oid(&uqa_sql::ColumnType::Integer) as u32;
    bytes.extend(integer.to_be_bytes());
    append_field(&mut bytes, Some(&13_i32.to_be_bytes()));
    bytes
}

#[test]
fn array_bounds_nulls_and_composite_fields_use_local_catalog_identity() {
    let (_fixture, mut client, oid, arr) = setup(true);
    let (pair, _) = oids(&mut client, "label_pair");
    let foreign_oid = oid.checked_add(1).unwrap();
    parse(&mut client, "", "SELECT $1, $2", &[arr, pair]);
    bind(
        &mut client,
        "",
        "",
        &[
            (1, Some(&array(foreign_oid))),
            (1, Some(&record(foreign_oid))),
        ],
        &[1],
    );
    client.send(b'D', b"P\0");
    execute(&mut client, "", 0);
    let r = sync(&mut client);
    tags(&r, b"12TDCZ");
    assert_eq!(types(&r[2].1), [(arr, 1), (pair, 1)]);
    assert_eq!(r[3].1, row(&[Some(&array(oid)), Some(&record(oid))]));
}

#[test]
fn unavailable_receive_and_send_fail_even_for_null_or_empty_input() {
    let (_fixture, mut client, oid, arr) = setup(false);
    let mut empty = vec![0; 8];
    empty.extend(oid.to_be_bytes());
    for (ty, bytes) in [(oid, None), (arr, Some(empty.as_slice()))] {
        parse(&mut client, "", "SELECT $1", &[ty]);
        bind(&mut client, "", "", &[(1, bytes)], &[]);
        execute(&mut client, "", 0);
        let r = sync(&mut client);
        tags(&r, b"1EZ");
        assert_eq!(fields(&r[1].1)[&b'C'], "42883");
    }
    parse(&mut client, "", "SELECT $1", &[oid]);
    bind(&mut client, "", "", &[(0, None)], &[1]);
    execute(&mut client, "", 0);
    let r = sync(&mut client);
    tags(&r, b"12EZ");
    assert_eq!(fields(&r[2].1)[&b'C'], "42883");
}

#[test]
fn failed_bind_aborts_the_segment_and_discards_messages_until_sync() {
    let (_fixture, mut client, oid, _) = setup(true);
    parse(
        &mut client,
        "write",
        "INSERT INTO labels_saved VALUES($1)",
        &[oid],
    );
    bind(&mut client, "", "write", &[(0, Some(b"before"))], &[]);
    execute(&mut client, "", 0);
    bind(&mut client, "", "write", &[(1, Some(b"bad prefix"))], &[]);
    bind(&mut client, "", "write", &[(0, Some(b"after"))], &[]);
    execute(&mut client, "", 0);
    let r = sync(&mut client);
    tags(&r, b"12CEZ");
    assert_eq!(r.last().unwrap().1, b"I");
    let res = evidence(&client.query("SELECT count(*) FROM labels_saved"));
    assert_eq!(res["results"][0]["rows"][0][0], "0");
    client.query("BEGIN");
    bind(&mut client, "", "write", &[(1, Some(b"bad prefix"))], &[]);
    let r = sync(&mut client);
    tags(&r, b"EZ");
    assert_eq!(r.last().unwrap().1, b"E");
    bind(&mut client, "", "write", &[(1, Some(b"bad prefix"))], &[]);
    let r = sync(&mut client);
    assert_eq!(fields(&r[0].1)[&b'C'], "25P02");
    parse(&mut client, "", "ROLLBACK", &[]);
    bind(&mut client, "", "", &[], &[]);
    execute(&mut client, "", 0);
    let r = sync(&mut client);
    tags(&r, b"12CZ");
    assert_eq!(r.last().unwrap().1, b"I");
}

#[test]
fn explicit_transaction_keeps_suspended_portals_across_sync() {
    let fixture = Fixture::new();
    let mut client = fixture.connect();
    parse(&mut client, "", "BEGIN", &[]);
    bind(&mut client, "", "", &[], &[]);
    execute(&mut client, "", 0);
    parse(
        &mut client,
        "",
        "SELECT i FROM generate_series(1,3) s(i) ORDER BY i",
        &[],
    );
    bind(&mut client, "active", "", &[], &[]);
    execute(&mut client, "active", 2);
    let r = sync(&mut client);
    tags(&r, b"12C12DDsZ");
    assert_eq!(r.last().unwrap().1, b"T");
    execute(&mut client, "active", 2);
    let r = sync(&mut client);
    tags(&r, b"DCZ");
    assert_eq!(r[0].1, row(&[Some(b"3")]));
    assert_eq!(client.query("COMMIT").last().unwrap().1, b"I");
}

const SIGNATURE: &[u8] = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0";

fn binary_input(client: &mut Client, sql: &str, data: &[u8]) -> Vec<Message> {
    client.send(b'Q', format!("{sql}\0").as_bytes());
    // Message boundaries split the signature, field lengths and type-specific bytes.
    for bytes in data.chunks(3) {
        client.send(b'd', bytes);
    }
    client.send(b'c', &[]);
    client.finish_query()
}

fn binary_stream(rows: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = SIGNATURE.to_vec();
    bytes.extend(rows.iter().flatten());
    bytes.extend((-1_i16).to_be_bytes());
    bytes
}

#[test]
fn binary_copy_preserves_nested_oids_bounds_and_one_message_per_row() {
    let (_fixture, mut client, oid, _) = setup(true);
    let created = client.query("CREATE TABLE nested (id int, v label, a label[], r label_pair)");
    tags(&created, b"CZ");
    let a = array(oid);
    let r = record(oid);
    let rows = [
        row(&[
            Some(&1_i32.to_be_bytes()),
            Some(b"\xfe\0blue"),
            Some(&a),
            Some(&r),
        ]),
        row(&[Some(&2_i32.to_be_bytes()), None, None, None]),
    ];
    let data = binary_stream(&rows);
    let input = binary_input(&mut client, "COPY nested FROM STDIN (FORMAT binary)", &data);
    tags(&input, b"GCZ");
    assert_eq!(input[0].1, [1, 0, 4, 0, 1, 0, 1, 0, 1, 0, 1]);
    assert_eq!(input[1].1, b"COPY 2\0");
    let output = client.query("COPY (SELECT * FROM nested ORDER BY id) TO STDOUT (FORMAT binary)");
    tags(&output, b"HdddcCZ");
    assert_eq!(output[0].1, input[0].1);
    assert_eq!(output[1].1, [SIGNATURE, rows[0].as_slice()].concat());
    assert_eq!(output[2].1, rows[1]);
    assert_eq!(output[3].1, (-1_i16).to_be_bytes());
    assert_eq!(output[5].1, b"COPY 2\0");
}

#[test]
fn simple_query_copy_uses_one_transaction_segment_and_reports_copy_fail() {
    let (_fixture, mut client, _, _) = setup(true);
    client.send(
        b'Q',
        b"INSERT INTO labels_saved VALUES('a'); COPY labels_saved FROM STDIN; SELECT 1\0",
    );
    client.send(b'd', b"b\n");
    client.send(b'f', b"client stopped\0");
    let response = client.finish_query();
    tags(&response, b"CGEZ");
    assert_eq!(fields(&response[2].1)[&b'C'], "57014");
    tags(&client.query("SELECT * FROM labels_saved"), b"TCZ");

    client.send(
        b'Q',
        b"COPY labels_saved FROM STDIN; COPY labels_saved TO STDOUT (FORMAT csv, HEADER)\0",
    );
    client.send(b'd', b"foo\\tbar\n");
    client.send(b'c', &[]);
    let response = client.finish_query();
    tags(&response, b"GCHddcCZ");
    assert_eq!(response[0].1, [0, 0, 1, 0, 0]);
    assert_eq!(response[3].1, b"value\n");
    assert_eq!(response[4].1, b"foo\tbar\n");
}

#[test]
fn malformed_copy_aborts_the_insert_and_discards_only_its_own_frames() {
    let (_fixture, mut client, _, _) = setup(true);
    let valid = row(&[Some(b"\xfe\0value")]);
    let mut truncated = binary_stream(std::slice::from_ref(&valid));
    truncated.truncate(truncated.len() - 3);
    let mut trailing = binary_stream(std::slice::from_ref(&valid));
    trailing.push(0);
    let mut flags = binary_stream(&[]);
    flags[11] = 1;
    for malformed in [
        truncated,
        trailing,
        flags,
        binary_stream(&[valid, row(&[None, None])]),
    ] {
        let result = binary_input(
            &mut client,
            "COPY labels_saved FROM STDIN (FORMAT binary)",
            &malformed,
        );
        tags(&result, b"GEZ");
        assert_eq!(fields(&result[1].1)[&b'C'], "22P04");
        tags(&client.query("SELECT * FROM labels_saved"), b"TCZ");
    }
}

#[test]
fn missing_copy_codec_rejects_an_empty_stream_before_the_response() {
    let (_fixture, mut client, _, _) = setup(false);
    for sql in [
        "COPY labels_saved FROM STDIN (FORMAT binary)",
        "COPY labels_saved TO STDOUT (FORMAT binary)",
    ] {
        let result = client.query(sql);
        tags(&result, b"EZ");
        assert_eq!(fields(&result[0].1)[&b'C'], "42883");
    }
}

#[test]
fn extended_copy_executes_at_portal_execution_after_statement_close() {
    let (_fixture, mut client, _, _) = setup(true);
    let data = binary_stream(&[row(&[Some(b"\xfe\0in")])]);
    parse(
        &mut client,
        "load",
        "COPY labels_saved FROM STDIN (FORMAT binary)",
        &[],
    );
    client.send(b'D', b"Sload\0");
    bind(&mut client, "input", "load", &[], &[]);
    client.send(b'C', b"Sload\0");
    execute(&mut client, "input", 0);
    client.send(b'd', &data);
    client.send(b'c', &[]);
    parse(
        &mut client,
        "",
        "COPY labels_saved TO STDOUT (FORMAT binary)",
        &[],
    );
    bind(&mut client, "", "", &[], &[]);
    client.send(b'D', b"P\0");
    execute(&mut client, "", 0);
    let result = sync(&mut client);
    tags(&result, b"1tn23GC12nHddcCZ");
    assert_eq!(result[6].1, b"COPY 1\0");
    assert_eq!(
        [result[11].1.as_slice(), result[12].1.as_slice()].concat(),
        data
    );
}

#[test]
fn cast_context_infers_the_parameter_at_parse_and_receives_binary_data() {
    let (_fixture, mut client, oid, _) = setup(true);
    for declarations in [&[][..], &[0][..]] {
        parse(&mut client, "", "SELECT $1::public.label", declarations);
        client.send(b'D', b"S\0");
        bind(&mut client, "", "", &[(1, Some(b"\xfe\0ok"))], &[]);
        execute(&mut client, "", 0);
        let result = sync(&mut client);
        tags(&result, b"1tT2DCZ");
        let mut desc = result[1].1.as_slice();
        assert_eq!(read_i16(&mut desc), 1);
        assert_eq!(read_i32(&mut desc) as u32, oid);
        assert_eq!(result[4].1, row(&[Some(b"ok")]));
    }
}

#[test]
fn mixed_builtin_and_package_parameters_round_trip_without_text_conversion() {
    let (_fixture, mut client, oid, _) = setup(true);
    let code = |ty: &uqa_sql::ColumnType| uqa_sql::catalog::type_metadata::pg_type_oid(ty) as u32;

    let types = [
        oid,
        code(&uqa_sql::ColumnType::Integer),
        code(&uqa_sql::ColumnType::Boolean),
        code(&uqa_sql::ColumnType::Bytea),
        code(&uqa_sql::ColumnType::Date),
        code(&uqa_sql::ColumnType::BigInteger),
    ];
    let fields = [
        Some(b"\xfe\0t".as_slice()),
        Some(&(-42i32).to_be_bytes()[..]),
        Some(&[1][..]),
        Some(b"\x00\xff".as_slice()),
        Some(&81i32.to_be_bytes()[..]),
        Some(&(i64::MAX).to_be_bytes()[..]),
    ];
    parse(&mut client, "", "SELECT $1,$2,$3,$4,$5,$6", &types);
    let values: Vec<_> = fields.iter().map(|v| (1, *v)).collect();
    bind(&mut client, "", "", &values, &[1]);
    execute(&mut client, "", 0);
    let result = sync(&mut client);
    tags(&result, b"12DCZ");
    assert_eq!(result[2].1, row(&fields));
}

#[test]
fn parameter_codec_failure_and_truncated_nested_input_leave_the_next_query_usable() {
    let (_fixture, mut client, oid, arr) = setup(true);
    let (pair, _) = oids(&mut client, "label_pair");
    for (ty, mut input, code) in [
        (oid, b"invalid".to_vec(), "22P03"),
        (arr, array(oid), "08P01"),
        (pair, record(oid), "08P01"),
    ] {
        input.pop();
        parse(&mut client, "", "SELECT $1", &[ty]);
        bind(&mut client, "", "", &[(1, Some(&input))], &[1]);
        execute(&mut client, "", 0);
        let result = sync(&mut client);
        tags(&result, b"1EZ");
        assert_eq!(fields(&result[1].1)[&b'C'], code);
        tags(&client.query("SELECT 1"), b"TDCZ");
    }
}

#[test]
fn mutation_descriptors_follow_returning_even_when_no_rows_are_changed() {
    let (_fixture, mut client, _, _) = setup(true);
    for sql in [
        "INSERT INTO labels_saved VALUES ('one')",
        "UPDATE labels_saved SET value='two'",
        "DELETE FROM labels_saved",
    ] {
        tags(&client.query(sql), b"CZ");
    }
    for sql in [
        "INSERT INTO labels_saved SELECT 'three' WHERE false",
        "UPDATE labels_saved SET value='four'",
        "DELETE FROM labels_saved",
    ] {
        tags(&client.query(sql), b"CZ");
        tags(&client.query(&format!("{sql} RETURNING value")), b"TCZ");
    }
}
