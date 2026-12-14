#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import argparse
import importlib.util
import pathlib
import sys
import tempfile
import unittest
from unittest import mock


ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "sync-uqa-pg-query.py"
SPEC = importlib.util.spec_from_file_location("sync_uqa_pg_query", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
SYNC = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = SYNC
SPEC.loader.exec_module(SYNC)


class SyncUQAPGQueryTest(unittest.TestCase):
    def test_identifier_quoting_tracks_the_grammar_during_import_and_check(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            keywords = root / "kwlist.h"
            generated = root / "quoting/keywords.rs"
            keywords.write_text(
                'PG_KEYWORD("alpha", ALPHA, UNRESERVED_KEYWORD, AS_LABEL)\n'
                'PG_KEYWORD("beta", BETA, COL_NAME_KEYWORD, BARE_LABEL) /* label */\n'
                'PG_KEYWORD("gamma", GAMMA, RESERVED_KEYWORD, AS_LABEL)\n',
                encoding="utf-8",
            )
            with mock.patch.multiple(SYNC, KEYWORD_LIST=keywords, QUOTED_KEYWORDS=generated):
                SYNC.sync_quoted_keywords(check=False)
                expected = generated.read_text(encoding="utf-8")
                self.assertNotIn('"alpha"', expected)
                self.assertIn('"beta"', expected)
                self.assertIn('"gamma"', expected)
                SYNC.sync_quoted_keywords(check=True)
                keywords.write_text(
                    'PG_KEYWORD("alpha", ALPHA, TYPE_FUNC_NAME_KEYWORD, BARE_LABEL)\n',
                    encoding="utf-8",
                )
                with self.assertRaisesRegex(RuntimeError, "drifted"):
                    SYNC.sync_quoted_keywords(check=True)
                self.assertEqual(generated.read_text(encoding="utf-8"), expected)

    def test_identifier_quoting_rejects_an_unrecognized_keyword_declaration(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "unexpected PostgreSQL keyword"):
            SYNC.quoted_keyword_source('PG_KEYWORD("changed", CHANGED, UNKNOWN)')

    def test_wrong_wrapper_or_library_stops_before_replacing_the_import(self) -> None:
        source = pathlib.Path("wrapper")
        for wrapper, library in (
            ("different", SYNC.PARSER_CHAIN["library_revision"]),
            (SYNC.PARSER_CHAIN["wrapper_revision"], "different"),
        ):
            with (
                self.subTest(wrapper=wrapper, library=library),
                mock.patch.object(
                    SYNC, "parse_args", return_value=argparse.Namespace(check=False, source=source)
                ),
                mock.patch.object(SYNC, "run", side_effect=[wrapper, library]),
                mock.patch.object(SYNC, "clear_imported_files") as clear,
            ):
                with self.assertRaisesRegex(RuntimeError, "HEAD is different"):
                    SYNC.main()
                clear.assert_not_called()

    def test_build_adaptation_removes_only_the_obsolete_plugin_attributes(self) -> None:
        body = '\nfn main() { println!("cargo:rerun-if-changed=libpg_query"); }\n'
        with tempfile.TemporaryDirectory() as directory:
            destination = pathlib.Path(directory)
            build = destination / "build.rs"
            build.write_text(
                '#![cfg_attr(feature = "clippy", feature(plugin))]\n'
                '#![cfg_attr(feature = "clippy", plugin(clippy))]\n' + body,
                encoding="utf-8",
            )
            with mock.patch.object(SYNC, "DEST", destination):
                SYNC.remove_legacy_clippy_plugin()
            self.assertEqual(build.read_text(encoding="utf-8"), body)

    def test_build_adaptation_rejects_an_unreviewed_upstream_header(self) -> None:
        source = '#![cfg_attr(feature = "new_feature", feature(plugin))]\nfn main() {}\n'
        with tempfile.TemporaryDirectory() as directory:
            destination = pathlib.Path(directory)
            build = destination / "build.rs"
            build.write_text(source, encoding="utf-8")
            with mock.patch.object(SYNC, "DEST", destination):
                with self.assertRaisesRegex(RuntimeError, "unexpected compiler-plugin"):
                    SYNC.remove_legacy_clippy_plugin()
            self.assertEqual(build.read_text(encoding="utf-8"), source)

    def test_format_imported_rust_uses_the_cargo_format_graph(self) -> None:
        with mock.patch.object(SYNC, "run") as run:
            SYNC.format_imported_rust()

        run.assert_called_once_with(
            ["cargo", "fmt", "--package", "uqa-pg-query"],
            cwd=SYNC.ROOT,
        )

    def test_import_is_formatted_before_checksums_are_written(self) -> None:
        imported = [("src/lib.rs", pathlib.Path("src/lib.rs"))]
        events: list[str] = []
        with (
            mock.patch.object(SYNC, "remove_legacy_clippy_plugin") as adapt_build,
            mock.patch.object(SYNC, "format_imported_rust") as format_imported,
            mock.patch.object(SYNC, "write_checksums") as write_checksums,
        ):
            adapt_build.side_effect = lambda: events.append("adapt")
            format_imported.side_effect = lambda: events.append("format")
            write_checksums.side_effect = lambda _imported: events.append("checksums")
            SYNC.finalize_import(imported)

        self.assertEqual(events, ["adapt", "format", "checksums"])
        adapt_build.assert_called_once_with()
        format_imported.assert_called_once_with()
        write_checksums.assert_called_once_with(imported)

    def test_check_mode_does_not_reformat_the_snapshot(self) -> None:
        arguments = argparse.Namespace(check=True, source=None)
        with (
            mock.patch.object(SYNC, "parse_args", return_value=arguments),
            mock.patch.object(SYNC, "check_tree") as check_tree,
            mock.patch.object(SYNC, "parse_checksums", return_value=[]),
            mock.patch.object(SYNC, "format_imported_rust") as format_imported,
            mock.patch("builtins.print"),
        ):
            self.assertEqual(SYNC.main(), 0)

        check_tree.assert_called_once_with()
        format_imported.assert_not_called()


if __name__ == "__main__":
    unittest.main()
