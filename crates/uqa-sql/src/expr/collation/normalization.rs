//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL Unicode normalization shares canonical ordering with the collation provider.
//! Each ICU iterator handles a single input scalar. The unbounded combining runs
//! and the result live in the statement's production budget.

use super::{identical::ordered_decomposition, ProductionControl, SQLError};
use crate::{
    ast::FunctionBinding,
    catalog::builtin_routines::{UnicodeFunction, UnicodeOperation},
    expr::{conversion::argument_text, Result},
};
use icu_normalizer::{
    properties::{CanonicalCombiningClassMap, CanonicalComposition},
    ComposingNormalizer, DecomposingNormalizer,
};
use icu_properties::{props::GeneralCategory, CodePointMapData};
use uqa_core::{
    memory::{Produced, ProductionString},
    Value, ValueRetentionError,
};

// PostgreSQL 18 and the pinned ICU4X 2.0 data share this Unicode release.
// The full scalar comparison checks the declared version and the data together.
const UNICODE_VERSION: &str = "16.0";

#[derive(Clone, Copy, Debug, Default)]
enum Form {
    #[default]
    NFC,
    NFD,
    NFKC,
    NFKD,
}

impl Form {
    fn read(value: &Value, control: &ProductionControl<'_>) -> Result<Self> {
        let form = argument_text(value, control)?;
        for (name, kind) in [
            ("NFC", Self::NFC),
            ("NFD", Self::NFD),
            ("NFKC", Self::NFKC),
            ("NFKD", Self::NFKD),
        ] {
            if form.eq_ignore_ascii_case(name) {
                return Ok(kind);
            }
        }
        let message = control.format(format_args!(
            "invalid normalization form: {}",
            form.as_ref()
        ))?;
        Err(SQLError::Routine {
            sqlstate: "22023".into(),
            message: message.into_parts().0,
        })
    }

    fn scalars(
        self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> std::result::Result<(Produced<Vec<char>>, usize), ValueRetentionError> {
        let decomposer = match self {
            Self::NFC | Self::NFD => DecomposingNormalizer::new_nfd(),
            Self::NFKC | Self::NFKD => DecomposingNormalizer::new_nfkd(),
        };
        let mut scalars = ordered_decomposition(text, decomposer, true, control)?;
        let length = if matches!(self, Self::NFC | Self::NFKC) {
            recompose(scalars.as_mut_slice(), control)?
        } else {
            scalars.len()
        };
        Ok((scalars, length))
    }

    fn convert(
        self,
        text: &str,
        check: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        let (scalars, length) = self.scalars(text, control)?;
        let normalized = &scalars[..length];
        if check {
            let mut input = text.chars();
            for &ch in normalized {
                control.check()?;
                if input.next() != Some(ch) {
                    return plain(Value::Bool(false), control);
                }
            }
            return plain(Value::Bool(input.next().is_none()), control);
        }
        let mut result = ProductionString::new(*control);
        for &ch in normalized {
            result.push(ch)?;
        }
        string(result.finish()?, control)
    }
}

/// Visit the normalized scalars of each NFKC fragment with the starting byte of its source.
/// ICU can handle a single scalar in bounded space. Combining sequences use the
/// same admitted ordering and composition as SQL NORMALIZE.
pub(in crate::expr) fn nfkc_fragments(
    text: &str,
    control: &ProductionControl<'_>,
    mut emit: impl FnMut(usize, char) -> std::result::Result<(), ValueRetentionError>,
) -> std::result::Result<(), ValueRetentionError> {
    let decomposer = DecomposingNormalizer::new_nfkd();
    let normalizer = ComposingNormalizer::new_nfkc();
    let mut input = text.char_indices().peekable();
    while let Some((start, first)) = input.next() {
        while let Some(&(_, next)) = input.peek() {
            if super::identical::composition_boundary_before(next, &decomposer) {
                break;
            }
            control.check()?;
            input.next();
        }
        let end = input.peek().map_or(text.len(), |&(offset, _)| offset);
        if end - start == first.len_utf8() {
            for scalar in normalizer.normalize_iter(std::iter::once(first)) {
                emit(start, scalar)?;
            }
        } else {
            let (scalars, length) = Form::NFKC.scalars(&text[start..end], control)?;
            for &scalar in &scalars[..length] {
                emit(start, scalar)?;
            }
        }
    }
    Ok(())
}

/// Compact in place. An intervening character blocks a pair when its combining
/// class is at least the current class. A successful composition consumes the
/// character and therefore leaves the previous blocking class unchanged.
fn recompose(
    scalars: &mut [char],
    control: &ProductionControl<'_>,
) -> std::result::Result<usize, ValueRetentionError> {
    let classes = CanonicalCombiningClassMap::new();
    let composition = CanonicalComposition::new();
    let mut starter: Option<usize> = None;
    let mut previous = 0;
    let mut written = 0;
    for index in 0..scalars.len() {
        control.check()?;
        let ch = scalars[index];
        let class = classes.get_u8(ch);
        if previous == 0 || previous < class {
            if let Some(at) = starter {
                if let Some(composite) = composition.compose(scalars[at], ch) {
                    scalars[at] = composite;
                    continue;
                }
            }
        }
        if class == 0 {
            starter = Some(written);
        }
        scalars[written] = ch;
        previous = class;
        written += 1;
    }
    Ok(written)
}

fn plain(value: Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    Ok(control.finish(value, control.empty_reservation())?)
}

fn string(value: Produced<String>, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let (text, memory) = value.into_parts();
    Ok(control.finish(Value::Str(text), memory)?)
}

fn assigned(text: &str, control: &ProductionControl<'_>) -> Result<bool> {
    let categories = CodePointMapData::<GeneralCategory>::new();
    for scalar in text.chars() {
        control.check()?;
        if categories.get(scalar) == GeneralCategory::Unassigned {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(in crate::expr) fn unicode_call<'a>(
    name: &str,
    binding: Option<&FunctionBinding>,
    args: impl ExactSizeIterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    let function = UnicodeFunction::for_call(name, binding)?;
    Some(evaluate(function, args, control))
}

fn evaluate<'a>(
    function: UnicodeFunction,
    mut args: impl ExactSizeIterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let entry = function.entry;
    let full = entry.argument_types.len();
    if !(full - entry.default_arguments..=full).contains(&args.len()) {
        return Err(SQLError::BadArity {
            name: entry.name.into(),
            expected: full.to_string(),
            actual: args.len(),
        });
    }
    let Some(value) = args.next() else {
        return string(control.copy_text(UNICODE_VERSION)?, control);
    };
    let form = args.next();
    if matches!(value, Value::Null) || matches!(form, Some(Value::Null)) {
        return plain(Value::Null, control);
    }
    let text = argument_text(value, control)?;
    match function.operation {
        UnicodeOperation::Assigned => plain(Value::Bool(assigned(&text, control)?), control),
        UnicodeOperation::Normalize | UnicodeOperation::IsNormalized => {
            let mode = form
                .map(|v| Form::read(v, control))
                .transpose()?
                .unwrap_or_default();
            mode.convert(
                &text,
                function.operation == UnicodeOperation::IsNormalized,
                control,
            )
        }
        UnicodeOperation::Version | UnicodeOperation::ICUVersion => Err(SQLError::Internal(
            "invalid Unicode version signature".into(),
        )),
    }
}

#[cfg(test)]
mod tests;
