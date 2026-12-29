//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_views_distinguish_text_and_range_bounds(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"
                CREATE FUNCTION public.lower(word text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT word';
                CREATE TABLE words(id integer PRIMARY KEY, word text COLLATE "C", span int4range, parts int4multirange);
                INSERT INTO words VALUES (1, 'ÉA', '[2,5)', '{[1,6)}'), (2, 'aZ', '[3,7)', '{[5,9)}'), (3, 'retire', '[1,4)', '{[4,7)}');
                CREATE VIEW bounds AS SELECT id, pg_catalog.lower(word) AS folded, pg_catalog.upper(word) AS raised,
                    public.lower(word) AS original, pg_catalog.lower(span) AS lo, pg_catalog.upper(span) AS hi,
                    pg_catalog.lower(parts) AS first_bound, pg_catalog.upper(parts) AS last_bound FROM words"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "DELETE FROM words WHERE id=3;
                UPDATE words SET word='ÖB', span='[6,8)', parts='{[3,5),[7,10)}' WHERE id=1;
                INSERT INTO words VALUES (4, 'Jé', '[9,11)', '{[7,8),[9,12)}')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT * FROM bounds ORDER BY id", &[])
                .unwrap()
                .rows
        },
    );
    // PostgreSQL 18.4 applies the column's C collation only to the text calls.
    for (rows, expected) in [
        (
            &initial,
            [
                (1, "Éa", "ÉA", "ÉA", [2, 5, 1, 6]),
                (2, "az", "AZ", "aZ", [3, 7, 5, 9]),
                (3, "retire", "RETIRE", "retire", [1, 4, 4, 7]),
            ],
        ),
        (
            &changed,
            [
                (1, "Öb", "ÖB", "ÖB", [6, 8, 3, 10]),
                (2, "az", "AZ", "aZ", [3, 7, 5, 9]),
                (4, "jé", "Jé", "Jé", [9, 11, 7, 12]),
            ],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, folded, raised, original, bounds)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["folded"], Value::Str(folded.into()));
            assert_eq!(row["raised"], Value::Str(raised.into()));
            assert_eq!(row["original"], Value::Str(original.into()));
            for (column, bound) in ["lo", "hi", "first_bound", "last_bound"]
                .into_iter()
                .zip(bounds)
            {
                assert_eq!(row[column], Value::Int(bound));
            }
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_routine_input_collations_follow_each_call(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"
                CREATE TABLE words(id integer PRIMARY KEY, word text COLLATE "C");
                INSERT INTO words VALUES (1, 'É'), (2, 'Á'), (3, 'Ö');
                CREATE FUNCTION folded(t text) RETURNS text LANGUAGE sql AS 'SELECT lower(t)';
                CREATE FUNCTION local_word(t text) RETURNS text LANGUAGE plpgsql AS
                  $$DECLARE v text := t; BEGIN RETURN lower(v); END$$;
                CREATE FUNCTION declared_word(t text) RETURNS text LANGUAGE plpgsql AS
                  $$DECLARE v text COLLATE pg_catalog."pg_unicode_fast" := t; BEGIN RETURN lower(v); END$$;
                SELECT folded(word), local_word(word), declared_word(word) FROM words ORDER BY id"#, &[]).unwrap();
        },
        |engine| {
            engine.sql(r#"
                UPDATE words SET word = 'Î' WHERE id = 2;
                DELETE FROM words WHERE id = 3;
                INSERT INTO words VALUES (4, 'Ü');
                CREATE OR REPLACE FUNCTION folded(t text) RETURNS text LANGUAGE sql AS 'SELECT lower($1)';
                CREATE OR REPLACE FUNCTION local_word(t text) RETURNS text LANGUAGE plpgsql AS
                  $$DECLARE v text COLLATE "pg_unicode_fast" := t; BEGIN RETURN lower(v); END$$;
                SELECT folded(word), local_word(word), declared_word(word) FROM words ORDER BY id"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    r#"SELECT id, folded(word) AS c, folded(word COLLATE "pg_unicode_fast") AS u,
                local_word(word) AS local_value, declared_word(word) AS explicit_value
                FROM words ORDER BY id"#,
                    &[],
                )
                .unwrap()
                .rows
        },
    );
    for (rows, expected, overridden) in [
        (
            initial,
            [(1, "É", "é"), (2, "Á", "á"), (3, "Ö", "ö")],
            false,
        ),
        (changed, [(1, "É", "é"), (2, "Î", "î"), (4, "Ü", "ü")], true),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, c, unicode)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["c"], Value::Str(c.into()));
            assert_eq!(row["u"], Value::Str(unicode.into()));
            assert_eq!(
                row["local_value"],
                Value::Str(if overridden { unicode } else { c }.into())
            );
            assert_eq!(row["explicit_value"], Value::Str(unicode.into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_word_index_and_view_keep_their_selected_inputs(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    r#"CREATE TABLE words (id integer PRIMARY KEY, word text COLLATE "unicode");
                CREATE UNIQUE INDEX word_key ON words ((replace(word,'a'::text,'b'::text)));
                CREATE VIEW word_bounds AS SELECT id, word, greatest(word,'B') AS hi FROM words;
                INSERT INTO words VALUES (1,'a'),(2,'B'),(3,'z'),(4,'f')"#,
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql("UPDATE words SET word='A' WHERE id=2; DELETE FROM words WHERE id=3; INSERT INTO words VALUES (5,'é')", &[]).unwrap();
        },
        |engine| {
            let probe = engine.sql("INSERT INTO words VALUES (99,'a') ON CONFLICT ((replace(word,'a','b'))) DO NOTHING RETURNING id", &[]).unwrap();
            assert!(probe.rows.is_empty());
            engine
                .sql("SELECT id, hi FROM word_bounds ORDER BY word, id", &[])
                .unwrap()
                .rows
        },
    );
    for (rows, expected) in [
        (initial, [(1, "B"), (2, "B"), (4, "f"), (3, "z")]),
        (changed, [(1, "B"), (2, "B"), (5, "é"), (4, "f")]),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, hi)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["hi"], Value::Str(hi.into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_rules_keep_suppressed_and_reintroduced_contractions(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("CREATE COLLATION word_order (provider=icu, locale='und', rules='&a<ch<ci[suppressContractions [c]]', deterministic=false);
                        CREATE TABLE words (id int, word text);
                        INSERT INTO words VALUES (1,'ch'),(2,'cz'),(3,'ci'),(4,'a');
                        CREATE VIEW ordered_words AS SELECT id, word COLLATE word_order AS word, hashtext(word COLLATE word_order) AS h FROM words", &[]).unwrap();
        },
        |engine| {
            engine.sql("DROP VIEW ordered_words;
                        DROP COLLATION word_order;
                        CREATE COLLATION new_order (provider=icu, locale='und', rules='&a<ch<ci[suppressContractions [c]]&z<ci', deterministic=false);
                        UPDATE words SET word='ci' WHERE id=1;
                        DELETE FROM words WHERE id=2;
                        INSERT INTO words VALUES (5,'b');
                        CREATE VIEW ordered_words AS SELECT id, word COLLATE new_order AS word, hashtext(word COLLATE new_order) AS h FROM words", &[]).unwrap();
        },
        |engine| {
            engine
                .sql("SELECT id, h FROM ordered_words ORDER BY word, id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| [row["id"].clone(), row["h"].clone()])
                .collect::<Vec<_>>()
        },
    );
    let row = |id, hash| [Value::Int(id), Value::Int(hash)];
    assert_eq!(
        initial,
        [
            row(4, -782_582_860),
            row(1, -245_588_535),
            row(3, -1_013_478_392),
            row(2, 950_739_720)
        ]
    );
    assert_eq!(
        changed,
        [
            row(4, -782_582_860),
            row(5, -1_471_574_348),
            row(1, 1_302_842_838),
            row(3, 1_302_842_838)
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_foreign_keys_use_the_referenced_collation(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE COLLATION folded (provider=icu, locale='und-u-ks-level1', deterministic=false);
                 CREATE TABLE parent_words(k text COLLATE folded PRIMARY KEY);
                 CREATE TABLE child_words(id int PRIMARY KEY, k text COLLATE folded REFERENCES parent_words ON UPDATE CASCADE ON DELETE CASCADE);
                 INSERT INTO parent_words VALUES ('Café'),('Été'),('stable');
                 INSERT INTO child_words VALUES (1,'CAFE'),(2,'ETE'),(3,'stable')",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION folded RENAME TO words_folded;
                 DELETE FROM parent_words WHERE k='cafe';
                 UPDATE parent_words SET k='FALL' WHERE k='ete';
                 INSERT INTO parent_words VALUES ('Noël');
                 INSERT INTO child_words VALUES (4,'NOEL')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let rows = engine
                .sql("SELECT c.k AS child, p.k AS parent, ROW(c.id,c.k)=ROW(c.id,p.k) AS same_key FROM child_words c JOIN parent_words p ON c.k=p.k ORDER BY c.id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| {
                    assert_eq!(row["same_key"], Value::Bool(true));
                    (row["child"].clone(), row["parent"].clone())
                })
                .collect::<Vec<_>>();
            let accepted = ["café", "fall", "noël", "STABLE", "absent"].map(|key| {
                engine.sql("BEGIN", &[]).unwrap();
                let result = engine.sql(
                    "INSERT INTO child_words VALUES (99,$1)",
                    &[uqa_sql::SQLParam::Scalar(Value::Str(key.into()))],
                );
                engine.sql("ROLLBACK", &[]).unwrap();
                if let Err(error) = &result {
                    assert_eq!(error.sqlstate(), Some("23503"));
                }
                result.is_ok()
            });
            (rows, accepted)
        },
    );
    assert_eq!(
        initial.0,
        [("CAFE", "Café"), ("ETE", "Été"), ("stable", "stable")]
            .map(|(child, parent)| (Value::Str(child.into()), Value::Str(parent.into())))
    );
    assert_eq!(initial.1, [true, false, false, true, false]);
    assert_eq!(
        changed.0,
        [("FALL", "FALL"), ("stable", "stable"), ("NOEL", "Noël")]
            .map(|(child, parent)| (Value::Str(child.into()), Value::Str(parent.into())))
    );
    assert_eq!(changed.1, [false, true, true, true, false]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_unique_indexes_detect_equivalent_writes(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE COLLATION folded (provider=icu, locale='und-u-ks-level1', deterministic=false);
                 CREATE TABLE words(id integer PRIMARY KEY, word text COLLATE folded, active boolean);
                 CREATE UNIQUE INDEX active_words ON words(word) WHERE active;
                 INSERT INTO words VALUES (1,'Résumé',true),(2,'Echo',true),(3,'Café',false)",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION folded RENAME TO folded_words;
                 DELETE FROM words WHERE id=1;
                 UPDATE words SET word='Été' WHERE id=2;
                 UPDATE words SET active=true WHERE id=3;
                 INSERT INTO words VALUES (4,'Delta',true)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            ["RESUME", "ECHO", "CAFE", "ETE", "delta"].map(|word| {
                engine.sql("BEGIN", &[]).unwrap();
                let rows = engine
                    .sql(
                        "INSERT INTO words VALUES (99,$1,true) ON CONFLICT DO NOTHING RETURNING id",
                        &[uqa_sql::SQLParam::Scalar(Value::Str(word.into()))],
                    )
                    .unwrap()
                    .rows;
                engine.sql("ROLLBACK", &[]).unwrap();
                rows.into_iter()
                    .map(|row| row["id"].clone())
                    .collect::<Vec<_>>()
            })
        },
    );
    let accepted = vec![Value::Int(99)];
    assert_eq!(
        initial,
        [
            vec![],
            vec![],
            accepted.clone(),
            accepted.clone(),
            accepted.clone()
        ]
    );
    assert_eq!(
        changed,
        [accepted.clone(), accepted, vec![], vec![], vec![]]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_index_builds_use_the_declared_key_collation(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    r#"CREATE COLLATION folded (provider=icu, locale='und-u-ks-level1', deterministic=false);
                       CREATE TABLE words(id integer, v text COLLATE folded);
                       INSERT INTO words VALUES (1,'Résumé'),(2,'RESUME');
                       CREATE UNIQUE INDEX binary_words ON words(v COLLATE "C")"#,
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION folded RENAME TO folded_words;
                     DELETE FROM words WHERE id=2;
                     UPDATE words SET v='Café' WHERE id=1;
                     INSERT INTO words VALUES (3,'Delta');
                     DROP INDEX binary_words;
                     CREATE UNIQUE INDEX current_words ON words(v)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let indexes = engine
                .sql(
                    "SELECT indexname FROM pg_indexes WHERE schemaname='public' AND tablename='words' ORDER BY indexname",
                    &[],
                )
                .unwrap()
                .rows
                .into_iter()
                .map(|row| row["indexname"].clone())
                .collect::<Vec<_>>();
            engine.sql("BEGIN", &[]).unwrap();
            let duplicate = engine
                .sql("CREATE UNIQUE INDEX probe_words ON words(v)", &[])
                .err()
                .map(|error| {
                    (
                        error.sqlstate().map(str::to_owned),
                        error.detail().map(str::to_owned),
                    )
                });
            engine.sql("ROLLBACK", &[]).unwrap();
            (indexes, duplicate)
        },
    );
    assert_eq!(initial.0, [Value::Str("binary_words".into())]);
    assert_eq!(
        initial.1,
        Some((
            Some("23505".into()),
            Some("Key (v)=(Résumé) is duplicated.".into())
        ))
    );
    assert_eq!(changed, (vec![Value::Str("current_words".into())], None));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_grouping_uses_the_bound_key_collations(#[case] provider: Provider) {
    let (original, updated) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE COLLATION folded (provider=icu, locale='und-u-ks-level1', deterministic=false);
                CREATE TABLE words (id integer PRIMARY KEY, v text COLLATE folded, w text COLLATE "C");
                INSERT INTO words VALUES (1,'a','A'),(2,'A','a'),(3,'á','A'),(4,'b','a'),(5,'B','A'),(6,NULL,'a'),(7,NULL,'a'),(8,'z','a');
                CREATE VIEW totals AS SELECT min(id) AS first_id, count(*) AS n FROM words GROUP BY v,w"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION folded RENAME TO renamed; UPDATE words SET v='b' WHERE id=1;
                DELETE FROM words WHERE id=5; INSERT INTO words VALUES (9,'Á','A')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT * FROM totals ORDER BY first_id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| (row["first_id"].clone(), row["n"].clone()))
                .collect::<Vec<_>>()
        },
    );
    for (actual, expected) in [
        (original, [(1, 2), (2, 1), (4, 1), (5, 1), (6, 2), (8, 1)]),
        (updated, [(1, 1), (2, 1), (3, 2), (4, 1), (6, 2), (8, 1)]),
    ] {
        assert_eq!(
            actual,
            expected.map(|(id, count)| (Value::Int(id), Value::Int(count)))
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_range_groups_use_the_subtype_collation(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE COLLATION word_order (provider=icu, locale='und-u-ks-level1', deterministic=false);
                 CREATE TYPE word_span AS RANGE (subtype=text, collation=word_order);
                 CREATE TABLE spans (id int, span word_span);
                 CREATE VIEW sizes AS SELECT count(*) AS n FROM spans GROUP BY span;
                 INSERT INTO spans VALUES (1,word_span('a','c')),(2,word_span('Á','C')),(3,'empty'),(4,word_span('b','d'))",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION word_order RENAME TO comparison_order;
                 DELETE FROM spans WHERE id=3;
                 UPDATE spans SET span=word_span('A','c') WHERE id=4;
                 INSERT INTO spans VALUES (5,'empty')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT n FROM sizes ORDER BY n", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| row["n"].clone())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(initial, [Value::Int(1), Value::Int(1), Value::Int(2)]);
    assert_eq!(changed, [Value::Int(1), Value::Int(3)]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_hashes_use_the_stored_text_collation(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE COLLATION word_order (provider=icu, locale='und-u-ks-level1', deterministic=false);
                 CREATE COLLATION display_order (provider=icu, locale='und', rules='!\u{200e}[caseFirst\u{200f}upper]@[reorder Greek Latin]&z<a', deterministic=false);
                 CREATE TABLE words (id int, word text COLLATE word_order);
                 CREATE VIEW word_hashes AS SELECT id, hashtext(word) AS h,
                        hashbpcharextended(word::char(24) COLLATE word_order, -17) AS seeded,
                        hashtext(word COLLATE display_order) AS display_hash FROM words;
                 INSERT INTO words VALUES (1,'café'),(2,'ABC'),(3,NULL),(4,'cafe\u{301}'),(7,'Ωa')",
                &[],
            ).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION word_order RENAME TO renamed_word_order;
                 ALTER COLLATION display_order RENAME TO renamed_display_order;
                 DELETE FROM words WHERE id=1;
                 UPDATE words SET word='Straße' WHERE id=2;
                 INSERT INTO words VALUES (5,'Strasse')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT id, h, seeded, display_hash FROM word_hashes ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows
                .into_iter()
                .map(|row| ["id", "h", "seeded", "display_hash"].map(|name| row[name].clone()))
                .collect::<Vec<_>>()
        },
    );
    let row = |id, h, seeded, display| [id, h, seeded, display].map(Value::Int);
    let null = [Value::Int(3), Value::Null, Value::Null, Value::Null];
    let accent = |id| row(id, 405_568_670, -6_175_072_019_910_887_286, 693_195_664);
    let greek_latin = row(7, 348_638_584, -830_595_020_833_025_315, 242_001_672);
    let street = |id, display| row(id, -1_933_859_117, 2_934_430_262_855_649_543, display);
    assert_eq!(
        initial,
        [
            accent(1),
            row(2, -972_553_683, 7_747_063_909_395_449_762, -1_791_126_709),
            null.clone(),
            accent(4),
            greek_latin.clone()
        ]
    );
    assert_eq!(
        changed,
        [
            street(2, -1_380_494_738),
            null,
            accent(4),
            street(5, 828_430_001),
            greek_latin
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_korean_search_hashes_use_the_declared_jamo_mappings(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("CREATE COLLATION initials (provider=icu, locale='ko-u-co-searchjl', deterministic=false);
                        CREATE TABLE names (id int, word text COLLATE initials);
                        INSERT INTO names VALUES (1,'가'),(2,'까'),(3,'각')", &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION initials RENAME TO search_order;
                        UPDATE names SET word='각각' WHERE id=1;
                        DELETE FROM names WHERE id=2;
                        INSERT INTO names VALUES (4,'\u{1100}\u{1161}')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT id, hashtext(word) AS h FROM names ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| [row["id"].clone(), row["h"].clone()])
                .collect::<Vec<_>>()
        },
    );
    let row = |id, hash| [Value::Int(id), Value::Int(hash)];
    assert_eq!(
        initial,
        [
            row(1, -1_616_428_612),
            row(2, -1_574_817_132),
            row(3, -181_899_368)
        ]
    );
    assert_eq!(
        changed,
        [
            row(1, -102_038_136),
            row(3, -181_899_368),
            row(4, -1_616_428_612)
        ]
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn libc_regex_view_restores_its_character_locale(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            let locale = if cfg!(windows) {
                ".UTF-8"
            } else if cfg!(target_os = "macos") {
                "en_US.UTF-8"
            } else {
                "C.UTF-8"
            };
            engine.sql(&format!("CREATE COLLATION regex_words (provider=libc, locale='{locale}');
                CREATE TABLE words (id int, word text COLLATE regex_words);
                CREATE VIEW letters AS SELECT id FROM words WHERE regexp_like(word, '^[[:alpha:]]+$');
                INSERT INTO words VALUES (1,'é'),(2,'7'),(3,'界'),(4,'!')"), &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER COLLATION regex_words RENAME TO renamed_words;
                DELETE FROM words WHERE id=1;
                UPDATE words SET word='Ω' WHERE id=2;
                INSERT INTO words VALUES (5,'ñ'),(6,'_')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT id FROM letters ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|row| row["id"].clone())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(initial, [Value::Int(1), Value::Int(3)]);
    assert_eq!(changed, [Value::Int(2), Value::Int(3), Value::Int(5)]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn custom_collations_retain_identity_and_dependencies_across_restores(#[case] provider: Provider) {
    let ((initial, initial_matches), (changed, changed_matches)) =
        compare_full_and_incremental_restores(
            provider,
            |engine| {
                engine
                .sql(
                    r#"CREATE SCHEMA forms;
                CREATE ROLE form_owner;
                CREATE COLLATION forms.letters (provider=icu, locale='und-u-ks-level1', deterministic=false);
                CREATE COLLATION forms.retired FROM pg_catalog."POSIX";
                CREATE COLLATION forms.stable (provider=builtin, locale='PG_UNICODE_FAST');
                COMMENT ON COLLATION forms.letters IS 'before';
                CREATE TABLE forms.words (id int, word text COLLATE forms.letters);
                CREATE VIEW forms.matching AS SELECT id FROM forms.words WHERE word LIKE 'stras%' AND (word COLLATE forms.stable) ~ '^[[:alpha:]]+$';
                INSERT INTO forms.words VALUES (1,'Straße'),(2,'Other'),(3,'STRASSE'),(5,'STRASSE7')"#,
                    &[],
                )
                .unwrap();
            },
            |engine| {
                engine
                    .sql(
                        "ALTER COLLATION forms.letters RENAME TO renamed;
                ALTER COLLATION forms.renamed OWNER TO form_owner;
                COMMENT ON COLLATION forms.renamed IS 'after';
                DROP COLLATION forms.retired;
                CREATE COLLATION forms.fresh FROM forms.stable;
                UPDATE forms.words SET word='strasse' WHERE id=2;
                DELETE FROM forms.words WHERE id=3;
                INSERT INTO forms.words VALUES (4,'Strasbourg'),(6,'stras0')",
                        &[],
                    )
                    .unwrap();
            },
            |engine| {
                let catalog = engine
                    .sql(
                        "SELECT c.oid, c.collname, r.rolname, c.collprovider, c.colllocale,
                    c.collversion, pg_collation_actual_version(c.oid) AS actual_version,
                    obj_description(c.oid,'pg_collation') AS comment
                 FROM pg_collation c JOIN pg_roles r ON r.oid=c.collowner
                 WHERE c.collnamespace='forms'::regnamespace ORDER BY c.collname",
                        &[],
                    )
                    .unwrap()
                    .rows;
                let matches = engine
                    .sql("SELECT id FROM forms.matching ORDER BY id", &[])
                    .unwrap();
                (
                    catalog,
                    matches
                        .rows
                        .into_iter()
                        .map(|row| row["id"].clone())
                        .collect::<Vec<_>>(),
                )
            },
        );
    let names = |rows: &[uqa_sql::ResultRow]| {
        rows.iter()
            .map(|r| r["collname"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&initial),
        ["letters", "retired", "stable"].map(|value| Value::Str(value.into()))
    );
    assert_eq!(
        names(&changed),
        ["fresh", "renamed", "stable"].map(|value| Value::Str(value.into()))
    );
    assert_eq!(initial[0]["oid"], changed[1]["oid"]);
    assert_eq!(initial[0]["comment"], Value::Str("before".into()));
    assert_eq!(changed[1]["comment"], Value::Str("after".into()));
    assert_eq!(changed[1]["rolname"], Value::Str("form_owner".into()));
    assert_eq!(initial[2], changed[2]);
    assert_eq!(changed[0]["actual_version"], Value::Str("1".into()));
    assert_eq!(initial_matches, [Value::Int(3)]);
    assert_eq!(changed_matches, [Value::Int(2), Value::Int(4)]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_views_keep_the_selected_argument_observers(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE SCHEMA observers;
                CREATE FUNCTION observers.pg_typeof(integer) RETURNS text LANGUAGE SQL IMMUTABLE AS $$ SELECT 'user'::text $$;
                CREATE FUNCTION observers."coalesce"(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$ SELECT $1 + $2 $$;
                CREATE TABLE observations(id int PRIMARY KEY, value text COLLATE "C");
                INSERT INTO observations VALUES (1,'a'),(2,'b'),(4,'same');
                CREATE VIEW observed AS SELECT id, value,
                    observers.pg_typeof(id) AS custom, pg_catalog.pg_typeof(id)::text AS kind,
                    pg_catalog.pg_collation_for(value) AS locale,
                    pg_catalog.pg_collation_for(value COLLATE "POSIX") AS explicit_locale,
                    COALESCE(value,'absent') AS picked,
                    observers."coalesce"(id,2) AS added, GREATEST(id,2) AS greatest,
                    LEAST(id,2) AS least, NULLIF(id,2) AS unequal FROM observations;
                CREATE VIEW ordered_observations AS SELECT
                    mode() WITHIN GROUP (ORDER BY id) = min(id) AS first_mode,
                    percentile_disc(0.5) WITHIN GROUP (ORDER BY id) AS median
                    FROM observations"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    r#"ALTER FUNCTION observers.pg_typeof(integer) RENAME TO selected_type;
                ALTER FUNCTION observers."coalesce"(integer,integer) RENAME TO added_pair;
                UPDATE observations SET value='changed' WHERE id=2;
                DELETE FROM observations WHERE id=1;
                INSERT INTO observations VALUES (3,NULL)"#,
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let rows = engine
                .sql("SELECT * FROM observed ORDER BY id", &[])
                .unwrap()
                .rows;
            let ordered = engine
                .sql("SELECT first_mode, median FROM ordered_observations", &[])
                .unwrap()
                .rows;
            (rows, ordered)
        },
    );
    for ((rows, ordered), values, median) in [
        (
            &initial,
            [(1, Some("a")), (2, Some("b")), (4, Some("same"))],
            2,
        ),
        (
            &changed,
            [(2, Some("changed")), (3, None), (4, Some("same"))],
            3,
        ),
    ] {
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0]["first_mode"], Value::Bool(true));
        assert_eq!(ordered[0]["median"], Value::Int(median));
        assert_eq!(rows.len(), values.len());
        for (row, (id, value)) in rows.iter().zip(values) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(
                row["value"],
                value.map_or(Value::Null, |s| Value::Str(s.into()))
            );
            assert_eq!(row["picked"], Value::Str(value.unwrap_or("absent").into()));
            assert_eq!(row["added"], Value::Int(id + 2));
            assert_eq!(row["greatest"], Value::Int(id.max(2)));
            assert_eq!(row["least"], Value::Int(id.min(2)));
            assert_eq!(
                row["unequal"],
                if id == 2 { Value::Null } else { Value::Int(id) }
            );
            assert_eq!(row["kind"], Value::Str("integer".into()));
            assert_eq!(row["custom"], Value::Str("user".into()));
            assert_eq!(row["locale"], Value::Str(r#""C""#.into()));
            assert_eq!(row["explicit_locale"], Value::Str(r#""POSIX""#.into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn installed_icu_call_collations_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE TABLE source_text (id int, name text COLLATE "tr-x-icu");
                CREATE VIEW lowered_text AS SELECT id, lower(name) AS folded, name < 'Z' AS before_z FROM source_text;
                INSERT INTO source_text VALUES (1,'I'),(3,'Z'),(4,'Ö')"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql("UPDATE source_text SET name='A' WHERE id=3; DELETE FROM source_text WHERE id=4; INSERT INTO source_text VALUES (2,'İstanbul')", &[])
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT id, folded, before_z, COLLATION FOR (folded) AS locale FROM lowered_text ORDER BY folded",
                    &[],
                )
                .unwrap()
                .rows
        },
    );
    for (rows, expected) in [
        (&initial, [(1, "ı", true), (4, "ö", true), (3, "z", false)]),
        (
            &changed,
            [(3, "a", true), (1, "ı", true), (2, "istanbul", true)],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, text, before_z)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["folded"], Value::Str(text.into()));
            assert_eq!(row["before_z"], Value::Bool(before_z));
            assert_eq!(row["locale"], Value::Str("\"tr-x-icu\"".into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_dictionary_titles_follow_the_selected_collation(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    r#"CREATE TABLE words (id int PRIMARY KEY, word text COLLATE "unicode");
                        INSERT INTO words VALUES (1,'ไทยๆabc'),(2,'မြန်မာꧦabc'),(3,'ລາວໆabc');
                        CREATE VIEW titles AS SELECT id, initcap(word) AS title FROM words"#,
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "UPDATE words SET word='ไทยๆๆabc' WHERE id=1;
                        DELETE FROM words WHERE id=2;
                        INSERT INTO words VALUES (4,'ខ្មែរៗabc')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT id, title FROM titles ORDER BY id", &[])
                .unwrap()
                .rows
        },
    );
    for (rows, expected) in [
        (initial, [(1, "ไทยๆabc"), (2, "မြန်မာꧦabc"), (3, "ລາວໆAbc")]),
        (changed, [(1, "ไทยๆๆAbc"), (3, "ລາວໆAbc"), (4, "ខ្មែរៗAbc")]),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, title)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["title"], Value::Str(title.into()));
        }
    }
}
