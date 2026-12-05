//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ASCII case-insensitive SQL names borrow normalized input and admit one buffer when folding is necessary.

use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString},
    ValueRetentionError,
};

pub enum FoldedName<'a> {
    Borrowed(&'a str),
    Owned(Produced<String>),
}

impl FoldedName<'_> {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(name) => name,
            Self::Owned(name) => name,
        }
    }
    pub fn reserved_bytes(&self) -> usize {
        match self {
            Self::Borrowed(_) => 0,
            Self::Owned(name) => name.reserved_bytes(),
        }
    }
}

impl std::ops::Deref for FoldedName<'_> {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

pub fn lowercase_name_with_control<'a>(
    name: &'a str,
    control: &ProductionControl<'_>,
) -> Result<FoldedName<'a>, ValueRetentionError> {
    control.check()?;
    for bytes in name.as_bytes().chunks(ProductionString::CHUNK_BYTES) {
        control.check()?;
        if bytes.iter().any(u8::is_ascii_uppercase) {
            let (mut folded, memory) = control.copy_text(name)?.into_parts();
            let mut remaining = folded.as_mut_str();
            while !remaining.is_empty() {
                control.check()?;
                let bytes = ProductionString::first_chunk(remaining).len();
                let (part, rest) = remaining.split_at_mut(bytes);
                part.make_ascii_lowercase();
                remaining = rest;
            }
            return Ok(FoldedName::Owned(control.finish(folded, memory)?));
        }
    }
    Ok(FoldedName::Borrowed(name))
}
