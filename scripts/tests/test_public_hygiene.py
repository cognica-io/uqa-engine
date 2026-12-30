#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import ast
import importlib.util
import pathlib
import subprocess
import tempfile
import unittest


SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "check-public-repository-hygiene.py"
SPEC = importlib.util.spec_from_file_location("uqa_public_hygiene", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
HYGIENE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(HYGIENE)


class PublicHygieneTest(unittest.TestCase):
    def test_rust_fields_methods_and_lifetimes_are_code(self):
        left, right, method = (name + "." + field for name, field in
                               [("left", "internal"), ("right", "internal"), ("engine", "local")])
        source = f"fn value<'a>(left: &'a Item) {{ {left} == {right}; {method}(); }}"
        self.assertEqual(HYGIENE.violating_lines("source.rs", source), [])

    def test_hosts_in_strings_raw_strings_and_nested_comments_are_rejected(self):
        host = "node." + "internal"
        for source in [
            f'let x = "{host}";', f'let x = b"{host}";',
            f'let x = r##"quoted \" data {host}"##;',
            f'let x = br#"{host}"#;', f'let x = cr#"{host}"#;',
            f'// {host}', f'/* outer /* nested */ {host} */',
            f'let c = \'"\'; let x = "{host}";',
            f'let c = \'/\'; /* {host} */',
            f'let x = "escaped \\\" {host}";',
            f'let x = "{host}', f'/* {host}',
        ]:
            with self.subTest(source=source):
                self.assertEqual(HYGIENE.violating_lines("source.rs", source), [1])
        self.assertEqual(HYGIENE.violating_lines("README.md", host), [1])

    def test_other_policies_apply_in_every_rust_context(self):
        names = {"cpubackend": {"CPUBackend"}}
        for text in [
            "/" + "Users/example/project/", "ghp_" + "a" * 24,
            "C" + "puBackend", "https://" + "192.168.1.3/api",
        ]:
            for source in [f'// {text}', f'let x = "{text}";']:
                with self.subTest(source=source):
                    self.assertEqual(HYGIENE.violating_lines("source.rs", source, names), [1])
        self.assertEqual(HYGIENE.violating_lines("source.rs", "C" + "puBackend", names), [1])

    def test_project_declarations_supply_the_spelling_in_code_and_prose(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "lib.rs").write_text(
                "// Unified Query Algebra\n"
                "pub struct BlockXYReader;\n"
                "pub struct DecoderXY;\n"
                "pub struct QZStream;\n"
                "pub enum Source {\n    XY,\n}\n"
                "pub const EXAMPLE: &str = r#\"\npub struct FakeXY;\n\"#;\n"
                "// pub struct AnotherXY;\n"
            )
            (root / "dependency.rs").write_text("pub struct DecoderXy;\n")
            (root / ".gitattributes").write_text("imported.h linguist-vendored\n")
            (root / "imported.h").write_text("BlockXyReader\n")
            (root / "consumer.py").write_text("reader = BlockXyReader()\n")
            (root / "catalog.tsv").write_text("UnknownQzEvent\tWaiting for input\n")
            (root / "README.md").write_text(
                "BlockXyReader\nSource::Xy\nBlockXYReader Source::XY\n"
                "DecoderXy DecoderXY\nFakeXy AnotherXy\nsource_xy BLOCK_XY_READER\nQZ streams\n"
                "UndeclaredQzBuffer\nupstream::OtherQzType\n"
            )
            (root / "example.rs").write_text(
                "// Unified Query Algebra\n// Source::Xy\npub struct FreshQzWriter;\npub struct ReadQz;\n"
            )
            self.assertEqual(HYGIENE.check_repository(root), [
                "README.md:1:BlockXyReader", "README.md:2:Source::Xy", "README.md:8:UndeclaredQzBuffer",
                "consumer.py:1:reader = BlockXyReader()", "example.rs:2:// Source::Xy",
                "example.rs:3:pub struct FreshQzWriter;", "example.rs:4:pub struct ReadQz;",
            ])

    def test_imported_rust_types_keep_their_declared_spelling(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "README.md").write_text("XY readers\n")
            (root / "types.rs").write_text("// Unified Query Algebra\npub struct XYWriter;\n")
            (root / "consumer.rs").write_text(
                "// Unified Query Algebra\n"
                "use external::{net::{XyListener, XyStream}, buffer::XyInput as XyReader};\n"
                "fn receive(listener: XyListener, stream: XyStream, reader: XyReader) {}\n"
                "use crate::XyWriter;\n"
                "pub struct XyPacket;\n"
            )
            self.assertEqual(
                [item.split(":", 2)[:2] for item in HYGIENE.check_repository(root)],
                [["consumer.rs", str(line)] for line in (2, 3, 4, 5)],
            )
            self.assertEqual(HYGIENE.imported_rust_names((root / "consumer.rs").read_text()),
                             {"XyListener", "XyStream", "XyInput"})

    def test_documented_expansion_supplies_a_spelling_without_a_correct_type(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "README.md").write_text(
                "The bounded-query ledger (BQL) uses RST (record stream tokens).\n"
                "An ordinary sort key (DESC) chooses direction.\n"
                "A user may write `custom query flag (CQF)` in a literal.\n"
            )
            (root / "types.rs").write_text(
                "// Unified Query Algebra\n"
                "pub struct BqlReader;\n"
                "pub enum Stage {\n    ReadRst,\n}\n"
                "struct DescKey;\nstruct CqfExample;\nstruct Rst;\n"
            )
            (root / "use.rs").write_text("// Unified Query Algebra\nuse crate::BqlReader;\n")
            self.assertEqual(
                [item.split(":", 2)[:2] for item in HYGIENE.check_repository(root)],
                [["types.rs", "2"], ["types.rs", "4"], ["types.rs", "8"], ["use.rs", "2"]],
            )

    def test_client_function_names_use_declared_and_documented_terms(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "README.md").write_text("The UVMODE field carries the query sample format (QSF).\n")
            (root / "lib.rs").write_text(
                "// Unified Query Algebra\n/// Read the `UVMODE` field.\n"
                "pub fn uvmode(&self) -> u8 { self.value }\n"
            )
            (root / "client.mjs").write_text(
                "function readUvMode() {}\nreadUvMode();\n"
                "export async function testQSF() {}\ntestQsf();\n"
                "external.testQsf();\nconst literal = `function exampleQsf() {}`;\n"
                "function qsf() {}\nfunction readQSFRecord() {}\n"
                "function cacheRecord() {}\n// function encodeQsf() {}\n"
                "export function $parseQsf() {}\n$parseQsf();\n"
            )
            (root / "client.go").write_text(
                "package client\nfunc readUVMODE() {}\nfunc run() { readUVMode() }\n"
                "func readQsfRecord() {}\n"
                "func ParseQsfData() {}\nfunc another() { ParseQsfData() }\n"
                "var sample = `function exampleQsf() {}`\n"
            )
            (root / ".gitattributes").write_text("third.mjs linguist-vendored\n")
            (root / "third.mjs").write_text("function thirdPartyQsf() {}\n")
            self.assertEqual(
                [item.split(":", 2)[:2] for item in HYGIENE.check_repository(root)],
                [["client.go", "3"], ["client.go", "4"], ["client.go", "5"], ["client.go", "6"],
                 ["client.mjs", "1"], ["client.mjs", "2"], ["client.mjs", "4"],
                 ["client.mjs", "11"], ["client.mjs", "12"]],
            )

    def test_expansions_come_from_prose_and_preserve_compound_word_initials(self):
        text = (
            "One QuickStream format (`QSF`) is compared with BNF (backus-naur form).\n"
            "The ordinary column heading (DESC) describes a direction.\n"
            "    sample test data (STD)\n"
            "~~~~text\nsample test data (STD)\n~~~\nsample test case (STC)\n~~~~\n"
            "Only prose introduces `example token stream (ETS)`.\n"
        )
        self.assertEqual(set(HYGIENE.expanded_initialisms(text)), {"QSF", "BNF"})

    def test_formal_titles_take_the_initials_of_their_capitalized_words(self):
        for name, term in (
            ("International Components for Unicode", "ICU"),
            ("Register of the Sample Tokens", "RST"),
            ("QuickStream", "QS"),
        ):
            for definition in (f"{name} ({term})", f"{term} ({name})"):
                with self.subTest(definition=definition):
                    self.assertEqual(list(HYGIENE.expanded_initialisms(definition)), [term])
        for text in (
            "Register unrelated tokens (RST)",
            "RST (Register of the Sample Tables including others)",
            "RST (example Register of the Sample Tables)",
        ):
            with self.subTest(text=text):
                self.assertEqual(list(HYGIENE.expanded_initialisms(text)), [])

    def test_declared_wire_names_apply_only_to_complete_rust_literals(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "README.md").write_text("XY readers\n")
            (root / "types.rs").write_text(
                "// Unified Query Algebra\npub struct XYReader;\npub enum Record {\n"
                '    #[serde(rename(serialize = "DiskXyTag", deserialize = r#"ReadXyTag"#), alias = "OldXyTag")]\n'
                "    Current,\n}\n"
                '// #[serde(rename = "FakeXyTag")]\n'
            )
            source = (
                "// Unified Query Algebra\n"
                'const DATA: &[&str] = &["DiskXyTag", r#"ReadXyTag"#, "OldXyTag"];\n'
                "pub struct DiskXyTag;\n"
                '// "OldXyTag" is prose here.\n'
                'const DESCRIPTION: &str = "ReadXyTag entries";\n'
                'const OTHER: &str = "FakeXyTag";\n'
                'const TEXT: &str = r#"DiskXyTag"#;\n'
                'const BYTES: &[u8] = b"DiskXyTag";\n'
                'const RAW_BYTES: &[u8] = br#"DiskXyTag"#;\n'
                'const C_STRING: &CStr = c"DiskXyTag";\n'
                'const RAW_C_STRING: &CStr = cr#"DiskXyTag"#;\n'
            )
            (root / "reader.rs").write_text(source)
            self.assertEqual(
                [item.split(":", 2)[:2] for item in HYGIENE.check_repository(root)],
                [["reader.rs", str(line)] for line in (3, 4, 5, 6, 8, 9, 10, 11)] + [["types.rs", "7"]],
            )

    def test_standalone_type_supplies_its_spelling_even_with_foreign_homonyms(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "README.md").write_text("QR blocks\n")
            (root / "reference.rs").write_text("pub struct QrRule;\npub struct QrReader;\n")
            (root / "definition.rs").write_text("// Unified Query Algebra\npub struct QR;\n")
            (root / "uses.rs").write_text(
                "// Unified Query Algebra\nuse crate::QR;\npub struct QrRule(QR);\n"
                "struct BufferedQr(QR);\nuse dependency::QrReader;\n"
            )
            self.assertEqual(HYGIENE.check_repository(root), [
                "uses.rs:3:pub struct QrRule(QR);", "uses.rs:4:struct BufferedQr(QR);",
            ])

    def test_documented_property_and_initialism_belong_to_different_owners(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "README.md").write_text("Random Access Memory (RAM)\nRamPage\n")
            (root / "memory.rs").write_text(
                "// Unified Query Algebra\nstruct RAMPage;\nstruct RamBuffer;\n"
            )
            (root / "cache.rs").write_text("// Unified Query Algebra\nstruct RamCache;\n")
            (root / "client.mjs").write_text("function readRamPage() {}\n")
            (root / "animals.rs").write_text(
                "// Unified Query Algebra\npub(super) enum Animal {\n"
                "    /// A `Ram` in the flock.\n    Ram,\n}\n"
                "enum Count {\n    RamCount,\n}\n"
                "fn count() { record(Animal::Ram, RamCount); }\n"
            )
            self.assertEqual(HYGIENE.check_repository(root), [
                "README.md:2:RamPage", "animals.rs:7:    RamCount,",
                "animals.rs:9:fn count() { record(Animal::Ram, RamCount); }",
                "cache.rs:2:struct RamCache;",
                "client.mjs:1:function readRamPage() {}", "memory.rs:3:struct RamBuffer;",
            ])

    def test_handwritten_serde_container_names_come_from_the_codec_arguments(self):
        source = (
            'use serde::Serialize;\nconst STORED_NAME: &str = "OldQrPlan";\n'
            'const UNUSED: &str = "UnusedQrPlan";\n'
            's.serialize_struct(STORED_NAME, 2);\nd.deserialize_struct("SavedQrPlan", fields, v);\n'
            '// d.deserialize_struct(UNUSED, fields, v);\n'
        )
        spans = HYGIENE.rust_text_ranges(source)
        self.assertEqual(HYGIENE.serialized_names(source, HYGIENE.code_without_text(source, spans), spans),
                         {"OldQrPlan", "SavedQrPlan"})

    def test_referenced_type_supplies_the_spelling_of_an_algorithm_name(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "algorithms.rs").write_text(
                "// Unified Query Algebra\npub struct BeamLine;\npub struct BARS;\n"
            )
            (root / "unrelated.rs").write_text("// Unified Query Algebra\nstruct ProgressBars;\n")
            (root / "registry.rs").write_text(
                "// Unified Query Algebra\npub enum Operation {\n"
                "    /// Run `BeamLine` on the input.\n    RunBeamline,\n"
                "    /// Run `BeamLine` on the output.\n    ReadBeamLine,\n"
                "    SkipBeamline,\n    /// Score with `BARS`.\n    ScoreBARS,\n}\n"
            )
            (root / "README.md").write_text("Operation::ReadBeamline\nBARS scoring\n")
            self.assertEqual(HYGIENE.check_repository(root), [
                "README.md:1:Operation::ReadBeamline", "registry.rs:4:    RunBeamline,",
            ])

    def test_line_numbers_survive_multiline_literals_comments_and_character_tokens(self):
        host = "node." + "local"
        field = "value." + "internal"
        source = f'''let c = '"';
let x = r#"first
{host}
"#;
/* outer
 /* nested */ {host}
*/
let x = {field};
'''
        self.assertEqual(HYGIENE.violating_lines("source.rs", source), [3, 6])

    def test_repository_covers_tracked_untracked_ignored_and_generated_inputs(self):
        host = "node." + "internal"
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / ".gitignore").write_text("ignored.txt\n")
            (root / "source.rs").write_text("let ok = left." + "internal;\n")
            (root / "tracked.md").write_text("text\u2028" + host + "\n")
            subprocess.run(["git", "add", "."], cwd=root, check=True)
            (root / "untracked.md").write_text(host + "\n")
            (root / "ignored.txt").write_text(host + "\n")
            evidence = root / "benchmarks/nori/evidence/report.json"
            evidence.parent.mkdir(parents=True)
            evidence.write_bytes(b"\0binary evidence")
            (root / "binary.bin").write_bytes(b"\0" + host.encode())
            (root / "external.rs").symlink_to(host)
            result = HYGIENE.check_repository(root)
            self.assertEqual(len(result), 4, result)
            self.assertIn("tracked.md:1:text\u2028" + host, result)
            self.assertTrue(any(line.startswith("untracked.md:1:") for line in result))
            self.assertTrue(any("generated benchmark reports" in line for line in result))
            self.assertIn("external.rs:1:" + host, result)

    def test_scanner_accepts_python_3_8_grammar(self):
        ast.parse(SCRIPT.read_text(), feature_version=8)


if __name__ == "__main__":
    unittest.main()
