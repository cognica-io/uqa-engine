//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

/// The characters classified as whitespace by `isspace` in the C locale.
pub fn is_c_space(character: impl Into<char>) -> bool {
    matches!(character.into(), '\t'..='\r' | ' ')
}
