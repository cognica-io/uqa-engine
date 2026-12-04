//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};
use crate::catalog::collations::{
    registry::{CollationChange, StoredCollation},
    CollationDefinition, CollationLocale,
};

syntax_enum!(CollationLocale<String> {
    DatabaseDefault, Builtin(value), Libc { collate, ctype }, Icu { locale, rules }
});
syntax_struct!(CollationDefinition<String> { locale, deterministic, encoding, version });
syntax_struct!(StoredCollation {
    identity,
    owner,
    definition
});
syntax_enum!(CollationChange { Defined(value), Removed });
