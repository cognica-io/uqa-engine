#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Check published text while distinguishing Rust syntax from literal data."""

from __future__ import annotations

import bisect
import collections
import fnmatch
import os
import pathlib
import re
import subprocess
import sys


MACHINE_PATH = re.compile(r"/Users/[A-Za-z0-9_.-]+/|/home/[A-Za-z0-9_.-]+/|[A-Za-z]:\\Users\\|file:///(?:Users|home)/")
CREDENTIAL = re.compile(r"github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|sk-[A-Za-z0-9_-]{20,}|-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----")
RUST_TYPE = re.compile(r"^(?P<indent>[ \t]*)(?:(?P<access>pub(?:\([^()\n]*\))?)\s+)?(?:unsafe\s+)?"
                       r"(?P<kind>struct|enum|trait|type)\s+(?P<name>[A-Z][a-zA-Z0-9_]*)", re.MULTILINE)
RUST_USE = re.compile(r"\buse\s+((?:::)?[\w\s:{},*#]+);")
RUST_IMPORT_LEAF = re.compile(r"\b([A-Z][A-Za-z0-9_]*)\b(?:\s+as\s+\w+)?\s*(?=[,}]|$)")
CAPITAL_COMPONENT = re.compile(r"[A-Z]{2,}(?=[A-Z][a-z]|[0-9_]|$)")
TITLE_COMPONENT = re.compile(r"[A-Z][a-z]+")
DOCUMENTED_TERM = re.compile(r"\b[A-Z]{2,}\b")
DEFINITION = re.compile(r"\b([A-Z]{2,})[ \t]+\(([A-Za-z]+(?:[ \t-]+[A-Za-z]+)*)\)|\(([A-Z]{2,})\)")
PREVIOUS_WORD = re.compile(r"(?<![A-Za-z0-9_])([A-Za-z]+)[ \t-]+\Z")
MARKDOWN_FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
MARKDOWN_CODE = re.compile(r"(`+)(.*?)\1")
RUSTDOC_NAME = re.compile(r"`([A-Z][a-zA-Z0-9]+)`")
RUST_ACCESSOR = re.compile(r"^[ \t]*(?:pub(?:\([^()\n]*\))?\s+)?(?:(?:const|async|unsafe)\s+)*"
                           r"fn\s+([a-z]+)\s*\(", re.MULTILINE)
CLIENT_FUNCTION = re.compile(r"^[ \t]*(?:(?:export|default|async|declare)\s+)*(?:function\b\s*\*?\s*|func\s+)"
                             r"([A-Za-z_$][a-zA-Z0-9_$]*)\s*(?=[(<\[])", re.MULTILINE)
CLIENT_NAME = re.compile(r"((?<!\.)\.(?!\.)\s*)?(?<![\w$])([A-Za-z_$][a-zA-Z0-9_$]*)(?![\w$])")
CLIENT_TEXT = r"""//[^\n]*|/\*[\s\S]*?(?:\*/|\Z)|"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'"""
JS_TEXT = re.compile(CLIENT_TEXT + r"|`(?:\\[\s\S]|[^`\\])*`")
GO_TEXT = re.compile(CLIENT_TEXT + r"|`[^`]*`")
JS_FILES = (".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", ".jsx", ".tsx")
NAME = re.compile(r"\b[A-Z][a-zA-Z0-9_]*\b")
RUST_NAME_LITERAL = re.compile(r'(?:r(?P<fence>#{0,255}))?"(?P<name>[A-Z][a-zA-Z0-9_]*)"(?(fence)(?P=fence))')
SERDE_ATTRIBUTE = re.compile(r"#\s*\[\s*serde\s*\(([^]]*)\)\s*\]")
SERDE_NAME_OPTION = re.compile(r"\b(?:(?:rename|alias)\s*=|rename\s*\(\s*(?:(?:serialize|deserialize)\s*=\s*,\s*)?(?:serialize|deserialize)\s*=)\s*\Z")
SERDE_STRUCT_CALL = re.compile(r"\.\s*(?:serialize|deserialize)_struct\s*\(")
STRING_CONSTANT = re.compile(r"\bconst\s+([A-Z][A-Z0-9_]*)\s*:\s*&\s*(?:'static\s+)?str\s*=")
CONSTANT_ARGUMENT = re.compile(r"([A-Z][A-Z0-9_]*)\s*,")
PRIVATE_HOST = re.compile(r"(?<![A-Za-z0-9_.-])(?:[A-Za-z0-9][A-Za-z0-9_-]*\.)+(?:internal|local)(?![A-Za-z0-9_.(-])|https?://(?:10\.|192\.168\.|172\.(?:1[6-9]|2[0-9]|3[01])\.)")
RUST_TOKEN = re.compile(r'''//|/\*|\b(?:br|cr|r)(?P<hashes>\#{0,255})"|(?P<character>'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|[\s\S])|[^'\\\n])')|(?:\b[bc])?"''')
BLOCK_TOKEN = re.compile(r"/\*|\*/")
STRING_TOKEN = re.compile(r'\\[\s\S]|"')
SCANNERS = {"scripts/check-public-repository-hygiene.sh", "scripts/check-public-repository-hygiene.py"}
PROJECT_HEADER = "Unified Query Algebra"
GENERATED = ("benchmarks/nori/evidence/**", "benchmarks/nori/*-evidence/**", "benchmarks/nori/*followup-evidence.json")


def rust_text_ranges(source: str) -> list[tuple[int, int]]:
    """Locate comments and string contents without interpreting source identifiers."""
    spans = []
    cursor = 0
    while token := RUST_TOKEN.search(source, cursor):
        start, cursor = token.span()
        spelling = token.group()
        if token.group("character") is not None:
            continue
        if spelling == "//":
            end = source.find("\n", cursor)
            cursor = len(source) if end < 0 else end
        elif spelling == "/*":
            depth = 1
            while depth and (boundary := BLOCK_TOKEN.search(source, cursor)):
                depth += 1 if boundary.group() == "/*" else -1
                cursor = boundary.end()
            if depth:
                cursor = len(source)
        elif token.group("hashes") is not None:
            delimiter = '"' + token.group("hashes")
            end = source.find(delimiter, cursor)
            cursor = len(source) if end < 0 else end + len(delimiter)
        else:
            while boundary := STRING_TOKEN.search(source, cursor):
                cursor = boundary.end()
                if boundary.group() == '"':
                    break
            else:
                cursor = len(source)
        spans.append((start, cursor))
    return spans


def code_without_text(source, spans):
    """Mask non-code tokens while preserving lines and offsets into the original source."""
    pieces = []
    cursor = 0
    for start, end in spans:
        pieces.extend((source[cursor:start], re.sub(r"[^\n]+", lambda m: " " * len(m[0]), source[start:end])))
        cursor = end
    pieces.append(source[cursor:])
    return "".join(pieces)


def serialized_names(source, code, spans):
    """Read external names from Serde attributes and handwritten struct codecs."""
    if "serde" not in code:
        return set()
    names = set()
    starts = [start for start, _ in spans]
    for attr in SERDE_ATTRIBUTE.finditer(code):
        first = bisect.bisect_left(starts, attr.start(1))
        last = bisect.bisect_left(starts, attr.end(1))
        for start, end in spans[first:last]:
            literal = RUST_NAME_LITERAL.fullmatch(source, start, end)
            if literal and SERDE_NAME_OPTION.search(code, attr.start(1), start):
                names.add(literal["name"])
    constants = {}
    for declaration in STRING_CONSTANT.finditer(code):
        literal = RUST_NAME_LITERAL.match(source, skip_space(source, declaration.end()))
        if literal:
            constants[declaration[1]] = literal["name"]
    for call in SERDE_STRUCT_CALL.finditer(code):
        argument = skip_space(source, call.end())
        literal = RUST_NAME_LITERAL.match(source, argument)
        if literal and source.startswith(",", skip_space(source, literal.end())):
            names.add(literal["name"])
        elif reference := CONSTANT_ARGUMENT.match(code, argument):
            if reference[1] in constants:
                names.add(constants[reference[1]])
    return names


def skip_space(source, position):
    while position < len(source) and source[position].isspace():
        position += 1
    return position


def rust_names(code: str):
    """Read type names and owner-qualified variants from rustfmt-formatted declarations."""
    for item in RUST_TYPE.finditer(code):
        name = item["name"]
        public = item["access"] == "pub"
        yield name, public, item.start("name")
        if item["kind"] == "enum":
            indent = item["indent"]
            end = re.compile(r"^" + indent + r"\}", re.MULTILINE).search(code, item.end())
            if end is not None:
                variants = re.compile(r"^" + indent + r"    ([A-Z][a-zA-Z0-9_]*)\s*[(,{=]", re.MULTILINE)
                for variant in variants.finditer(code, item.end(), end.start()):
                    yield name + "::" + variant[1], public, variant.start(1)


def documented_types(lines, index):
    """Read inline type references in the Rustdoc attached to a declaration."""
    while index > 0:
        index -= 1
        line = lines[index].lstrip()
        if line.startswith("///"):
            yield from RUSTDOC_NAME.findall(line)
        elif not line.startswith("#["):
            break


def preceding_words(prose, end):
    while word := PREVIOUS_WORD.search(prose, 0, end):
        yield word[1]
        end = word.start()


def matches_expansion(term, words_in_reverse, *, entire, title_case):
    """Match each word's initials, or the capitalized words of a formal title."""
    remaining = term
    for word in words_in_reverse:
        if title_case and word[0].islower():
            if remaining == term or not remaining:
                return False
            continue
        initials = word[0].upper() + "".join(re.findall(r"(?<=[a-z])[A-Z]", word))
        if not remaining.endswith(initials):
            return False
        remaining = remaining[:-len(initials)]
        if not remaining and not entire:
            return True
    return not remaining


def expanded_initialisms(source: str):
    """Read an initialism explicitly paired with its full name in prose."""
    fence = ""
    for line in source.splitlines():
        marker = MARKDOWN_FENCE.match(line)
        if fence:
            if marker and marker[1].startswith(fence) and not line[marker.end():].strip():
                fence = ""
            continue
        if marker:
            fence = marker[1]
            continue
        if "(" not in line or line.startswith(("    ", "\t")):
            continue
        prose = MARKDOWN_CODE.sub(lambda m: m[2] if DOCUMENTED_TERM.fullmatch(m[2]) else "|", line)
        for match in DEFINITION.finditer(prose):
            leading, expansion, trailing = match.groups()
            term = leading or trailing
            for title_case in (False, True):
                words = (reversed(re.findall(r"[A-Za-z]+", expansion)) if leading
                         else preceding_words(prose, match.start()))
                if matches_expansion(term, words, entire=bool(leading), title_case=title_case):
                    yield term
                    break


def canonical_names(root: pathlib.Path, files: list[str], imported: set[str]):
    declarations = []
    spellings = collections.defaultdict(set)
    terms, public_words, documented, mentions = set(), set(), set(), set()
    defined = set()
    accessor_terms = set()
    public_types = collections.defaultdict(set)
    external_names = collections.defaultdict(set)
    owned_types = set()
    references = collections.defaultdict(set)
    documented_variants = set()
    standalone_types = set()
    wire_names = set()
    for name in files:
        path = root / name
        manual = name in {"README.md", "HISTORY.md"} or (name.startswith("docs/") and name.endswith(".md"))
        if not (manual or name.endswith(".rs")) or path.is_symlink() or not path.is_file():
            continue
        source = path.read_text(encoding="utf-8", errors="replace")
        if manual:
            documented.update(DOCUMENTED_TERM.findall(source))
            if name not in imported:
                defined.update(expanded_initialisms(source))
            mentions.update(NAME.findall(source))
            continue
        owned = name not in imported and PROJECT_HEADER in source[:200]
        scopes = collections.defaultdict(lambda: collections.defaultdict(list))
        spans = rust_text_ranges(source)
        code = code_without_text(source, spans)
        line_breaks = [match.start() for match in re.finditer("\n", code)]
        lines = source.split("\n") if owned else ()
        if owned:
            wire_names.update(serialized_names(source, code, spans))
            for method in RUST_ACCESSOR.finditer(code):
                term = method[1].upper()
                line = bisect.bisect_left(line_breaks, method.start(1))
                if term in documented_types(lines, line):
                    accessor_terms.add(term)
        used_terms = set(DOCUMENTED_TERM.findall(code)) if owned else set()
        for spelling, public, position in rust_names(code):
            spellings[spelling.lower()].add(spelling)
            owner, _, leaf = spelling.rpartition("::")
            if public:
                for word in TITLE_COMPONENT.findall(leaf):
                    if owner or not owned:
                        public_words.add(word.upper())
                    else:
                        public_types[word.upper()].add((name, leaf))
            if owned:
                index = bisect.bisect_left(line_breaks, position)
                scopes[owner][leaf].append(1 + index)
                references[name, spelling].update(documented_types(lines, index))
                if owner and TITLE_COMPONENT.fullmatch(leaf) and leaf in references[name, spelling]:
                    documented_variants.add(leaf.upper())
                if not owner:
                    owned_types.add(leaf)
                if not owner and DOCUMENTED_TERM.fullmatch(leaf):
                    standalone_types.add(leaf)
            else:
                external_names[spelling.lower()].add(spelling)
        for owner, leaves in scopes.items():
            local_terms = {term for leaf in leaves if owner or not leaf.isupper()
                           for term in CAPITAL_COMPONENT.findall(leaf)}
            terms.update(local_terms)
            declarations.append((name, owner, leaves, local_terms, used_terms))

    # Compare complete symbols when independent APIs use the same letters differently.
    # An owning module's declared spelling also supplies the components of new names.
    for word, declarations_by_file in public_types.items():
        if (len({name for name, _ in declarations_by_file}) > 1
                or any(leaf in mentions for _, leaf in declarations_by_file)):
            public_words.add(word)
    # A standalone type can also spell an ordinary word in another domain.
    # Its declaration, uses and attached Rustdoc identify which compounds refer to it.
    unambiguous = (terms & documented) - public_words - standalone_types
    documented_words = {word.upper() for word in owned_types & mentions if TITLE_COMPONENT.fullmatch(word)}
    unambiguous.update(defined - standalone_types - documented_words)
    # A named property in an enum's Rustdoc can also be an initialism in
    # another API. Keep the declaring scope and exact symbol checks for both.
    unambiguous.difference_update(documented_variants)
    checked = {}
    inconsistent_declarations = collections.defaultdict(set)
    for file, owner, leaves, local_terms, used_terms in declarations:
        canonical = unambiguous | ((local_terms | (used_terms & standalone_types)) & documented)
        prefix = owner + "::" if owner else ""
        for leaf in leaves:
            expected = TITLE_COMPONENT.sub(
                lambda m: m[0].upper() if m[0].upper() in canonical else m[0], leaf
            )
            referenced = False
            for term in sorted(references[file, prefix + leaf] & owned_types, key=lambda t: (-len(t), t)):
                if term.lower() in expected.lower():
                    pattern = r"(?=[A-Z])(?i:" + re.escape(term) + r")(?=[A-Z0-9_]|$)"
                    expected, matches = re.subn(pattern, term, expected)
                    referenced |= bool(matches)
            key = (prefix + leaf).lower()
            if expected != leaf:
                alternatives = checked.setdefault(key, set())
                alternatives.add(prefix + expected)
                alternatives.update(external_names[key])
                inconsistent_declarations[file].update(leaves[leaf])
            elif (referenced or re.search(r"[A-Z]{2}", leaf)) and (owner or not leaf.isupper()):
                checked.setdefault(key, set()).update(spellings[key])
    alternatives = "|".join(re.escape(term.title()) for term in sorted(unambiguous))
    components = re.compile(r"(?:" + alternatives + r")(?=[A-Z0-9_]|$)") if alternatives else None
    # A host-language accessor can be all lowercase while its documentation names the exact field.
    client_terms = unambiguous | ((accessor_terms & documented) - public_words - documented_words)
    alternatives = "|".join(sorted(client_terms, key=lambda term: (-len(term), term)))
    client_components = (re.compile(r"(?=[A-Z])(?i:" + alternatives + r")(?=[A-Z0-9_]|$)", re.ASCII)
                         if alternatives else None)
    return checked, components, wire_names, inconsistent_declarations, client_components


def client_function_positions(source, text_tokens, components):
    """Check project-declared functions and direct references within the same source file."""
    code = code_without_text(source, (match.span() for match in text_tokens.finditer(source)))
    names = collections.defaultdict(set)
    for match in CLIENT_FUNCTION.finditer(code):
        name = match[1]
        if components.search(name):
            names[name.lower()].add(components.sub(lambda word: word[0].upper(), name))
    if names:
        for match in CLIENT_NAME.finditer(code):
            selector, name = match.groups()
            expected = names.get(name.lower())
            if not selector and expected and name not in expected:
                yield match.start(2)


def imported_rust_names(source):
    """The source spelling of a Rust import belongs to the exporting module. An alias is declared locally."""
    code = code_without_text(source, rust_text_ranges(source))
    names = set()
    for declaration in RUST_USE.finditer(code):
        tree = declaration[1].strip()
        if tree.startswith(("crate::", "self::", "super::")):
            continue
        names.update(match[1] for match in RUST_IMPORT_LEAF.finditer(tree))
    return names


def violating_lines(name: str, source: str, names=None, components=None, wire_names=(), client_components=None) -> list[int]:
    positions = {match.start() for pattern in (MACHINE_PATH, CREDENTIAL)
                 for match in pattern.finditer(source)}
    if client_components and name.endswith((*JS_FILES, ".go")):
        tokens = GO_TEXT if name.endswith(".go") else JS_TEXT
        positions.update(client_function_positions(source, tokens, client_components))
    if names or components:
        names = names or {}
        literal_starts = None
        imports = None
        for match in NAME.finditer(source):
            spelling = match.group()
            if (spelling in wire_names and name.endswith(".rs") and match.start() > 0
                    and source[match.start() - 1] == '"' and source[match.end():match.end() + 1] == '"'):
                if literal_starts is None:
                    literal_starts = {
                        literal.start("name") for start, end in rust_text_ranges(source)
                        if (literal := RUST_NAME_LITERAL.fullmatch(source, start, end))
                    }
                if match.start() in literal_starts:
                    continue
            accepted = names.get(spelling.lower())
            follows_owner = source[max(0, match.start() - 2):match.start()] == "::"
            has_member = source.startswith("::", match.end())
            if accepted:
                if spelling not in accepted and not spelling.isupper():
                    positions.add(match.start())
            elif components and not follows_owner and not has_member:
                component = components.search(spelling)
                if component and component[0] != spelling:
                    if imports is None:
                        imports = imported_rust_names(source) if name.endswith(".rs") else set()
                    if spelling not in imports:
                        positions.add(match.start())
            if has_member and (member := NAME.match(source, match.end() + 2)):
                reference = spelling + "::" + member[0]
                accepted = names.get(reference.lower())
                if accepted and reference not in accepted:
                    positions.add(match.start())
    hosts = list(PRIVATE_HOST.finditer(source))
    spans = rust_text_ranges(source) if hosts and name.endswith(".rs") else None
    starts = [start for start, _ in spans] if spans is not None else []
    for match in hosts:
        if spans is not None:
            index = bisect.bisect_right(starts, match.start()) - 1
            if index < 0 or match.start() >= spans[index][1]:
                continue
        positions.add(match.start())
    return sorted({source.count("\n", 0, position) + 1 for position in positions})


def check_repository(root: pathlib.Path) -> list[str]:
    ls_files = ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"]

    def paths(*patterns):
        output = subprocess.check_output([*ls_files, "--", *patterns], cwd=root)
        return {os.fsdecode(path) for path in output.split(b"\0") if path}

    files = sorted(paths())
    imported = paths(":(attr:linguist-vendored)", ":(attr:linguist-generated)")
    names, components, wire_names, declarations, client_components = canonical_names(root, files, imported)
    violations = []
    for name in files:
        path = root / name
        if name in SCANNERS or not (path.is_symlink() or path.is_file()):
            continue
        if any(fnmatch.fnmatchcase(name, pattern) for pattern in GENERATED):
            violations.append(f"{name}: generated benchmark reports belong in target/benchmark-runs or CI artifacts")
        if path.is_symlink():
            source = os.readlink(path)
            source_name = "symlink"
        else:
            with path.open("rb") as stream:
                prefix = stream.read(8192)
                if b"\0" in prefix:
                    continue
                content = prefix + stream.read()
            if b"\0" in content:
                continue
            source = content.decode("utf-8", errors="replace")
            source_name = name
        lines = source.split("\n")
        authored = name not in imported and not path.is_symlink()
        identifiers = name.endswith((".rs", ".md")) or PROJECT_HEADER in source[:200]
        findings = violating_lines(source_name, source, names if authored else None,
                                   components if authored and identifiers else None,
                                   wire_names if authored else (), client_components if authored else None)
        violations.extend(f"{name}:{line}:{lines[line - 1]}"
                          for line in sorted(set(findings).union(declarations.get(name, ()))))
    return violations


def main() -> int:
    violations = check_repository(pathlib.Path.cwd())
    if violations:
        print("Public repository hygiene violations found:", file=sys.stderr)
        print("\n".join(violations), file=sys.stderr)
        return 1
    print("Public repository hygiene OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
