//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{plain, string};
use crate::catalog::collations::InputCollation;
use crate::{
    error::{Result, SQLError},
    expr::{
        conversion::{
            argument_text, character_count, character_offsets, to_i64_with_control,
            value_to_string_with_control,
        },
        datums::binary_payload,
        out_of_range,
        scalar_helpers::{casing::CaseMapping, CompiledLikePattern},
    },
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString, ProductionVec},
    Value,
};

pub(in crate::expr) fn standard(
    function: crate::catalog::builtin_routines::StandardFunction,
    args: &[Value],
    context: Option<&crate::expr::EvalContext<'_>>,
    collation: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use crate::ast::FunctionCallSyntax as S;
    control.check()?;
    let entry = function.entry;
    if args.len() != entry.argument_types.len() {
        return Err(SQLError::BadArity {
            name: entry.name.into(),
            expected: entry.argument_types.len().to_string(),
            actual: args.len(),
        });
    }
    if entry.strict && args.iter().any(|arg| matches!(arg, Value::Null)) {
        return plain(Value::Null, control);
    }
    match function.syntax {
        S::TrimBoth | S::TrimLeading | S::TrimTrailing => trim(
            args,
            function.syntax != S::TrimTrailing,
            function.syntax != S::TrimLeading,
            control,
        ),
        S::XMLExists => {
            let path = argument_text(&args[0], control)?;
            let document = argument_text(&args[1], control)?;
            let exists = crate::xml::exists(&path, &document, control, |notice| {
                if let Some(engine) = context.and_then(|context| context.engine) {
                    engine.sql_notice(notice);
                }
            })?;
            plain(Value::Bool(exists), control)
        }
        S::Overlay => overlay(args, control),
        S::Position => search(args, collation, control),
        S::Substring => substring(args, control),
        S::TimeZone => crate::expr::time::eval_timezone(args, context, control),
        S::Overlaps => crate::expr::time::overlaps(args, context, control),
        // The embedded session has no external authentication exchange.
        S::SystemUser => plain(Value::Null, control),
        _ => Err(SQLError::UnknownFunction(entry.name.into())),
    }
}

/// Text operations under the call's input collation, `PostgreSQL`'s `inputcollid`.
pub(super) fn evaluate_collated(
    name: &str,
    args: &[Value],
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    match name {
        "upper" | "lower" | "casefold" | "initcap" => case_mapping(name, args, collation, control),
        "like" | "ilike" => like(args, name == "ilike", collation, control),
        "starts_with" => starts_with(args, collation, control),
        "replace" => replace(args, collation.oid, control),
        "strpos" => search(args, collation.oid, control),
        "split_part" => crate::expr::scalar_math::split_part(args, collation.oid, control),
        "string_to_array" => {
            crate::expr::scalar_postgres::string_to_array(args, collation.oid, control)
        }
        _ => unreachable!("collated text family membership was checked"),
    }
}

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    match name {
        "reverse" => unary(name, args, control),
        "length" | "char_length" | "character_length" => {
            length(args, name == "length", false, control)
        }
        "octet_length" => length(args, true, true, control),
        "concat_op" => concat(args, control),

        "substr" => substring(args, control),
        "left" | "right" => left_or_right(args, name == "right", control),
        "starts_with" | "replace" | "strpos" => evaluate_collated(
            name,
            args,
            (crate::catalog::collations::DEFAULT_COLLATION_OID as u32).into(),
            control,
        ),
        "ascii" => {
            let source = value_to_string_with_control(&args[0], control)?;
            plain(
                Value::Int(
                    source
                        .chars()
                        .next()
                        .map_or(0, |character| i64::from(u32::from(character))),
                ),
                control,
            )
        }
        "chr" => {
            let value = to_i64_with_control(&args[0], control)?;
            let character = u32::try_from(value)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| {
                    SQLError::TypeMismatch(format!("chr: invalid code point {value}"))
                })?;
            let mut output = ProductionString::new(*control);
            output.push(character)?;
            string(output.finish()?, control)
        }
        "like_escape" | "similar_to_escape" => {
            crate::expr::pattern::escape(name == "similar_to_escape", args, control)
        }
        _ => unreachable!("text family membership was checked"),
    }
}

fn unary(name: &str, args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    debug_assert_eq!(name, "reverse");
    if let [value] = args {
        if let Some(payload) = binary_payload(value, control)? {
            let mut output = ProductionVec::new(*control);
            for byte in payload.bytes().iter().rev() {
                output.push_copy(*byte)?;
            }
            let (output, memory) = output.finish()?.into_parts();
            return Ok(control.finish(Value::Bytes(output), memory)?);
        }
    }
    let Some(value) = args.first() else {
        return Err(SQLError::TypeMismatch("string fn needs 1 arg".into()));
    };
    if matches!(value, Value::Null) {
        return plain(Value::Null, control);
    }
    let source = value_to_string_with_control(value, control)?;
    let mut output = ProductionString::new(*control);
    for character in source.chars().rev() {
        output.push(character)?;
    }
    string(output.finish()?, control)
}

/// `lower`, `upper`, `casefold` and `initcap` are strict; a non-NULL input selects its provider from the input collation, so an indeterminate collation is reported only for a value the function maps. `casefold` reports `lower()` in that diagnostic, as `str_casefold` does.
fn case_mapping(
    name: &str,
    args: &[Value],
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let Some(value) = args.first() else {
        return Err(SQLError::TypeMismatch("string fn needs 1 arg".into()));
    };
    if matches!(value, Value::Null) {
        return plain(Value::Null, control);
    }
    let source = argument_text(value, control)?;
    let subject = match name {
        "upper" => "upper() function",
        "initcap" => "initcap() function",
        _ => "lower() function",
    };
    collation.with_definition(subject, |definition| {
        let mapping = CaseMapping::new(definition.locale.ctype()?);
        let output = match name {
            "upper" => mapping.uppercase(&source, control)?,
            "lower" => mapping.lowercase(&source, control)?,
            "casefold" => mapping.fold(&source, control)?,
            "initcap" => mapping.titlecase(&source, control)?,
            _ => unreachable!("case-mapping family"),
        };
        string(output, control)
    })
}

fn length(
    args: &[Value],
    bytes: bool,
    octets: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let [value] = args else {
        return Err(SQLError::TypeMismatch(
            if octets {
                "octet_length takes 1 arg"
            } else {
                "length takes 1 arg"
            }
            .into(),
        ));
    };
    if bytes {
        if let Some(length) = crate::expr::datums::binary_length(value, control)? {
            return plain(Value::Int(length), control);
        }
    }
    let length = match value {
        Value::Null => return plain(Value::Null, control),
        Value::Str(text) => {
            if octets {
                text.len()
            } else {
                character_count(text, control)?
            }
        }
        Value::FixedChar(text) => {
            if octets {
                text.len()
            } else {
                character_count(text.trim_end_matches(' '), control)?
            }
        }
        Value::Bytes(bytes_value) if bytes => bytes_value.len(),
        _ => {
            return Err(SQLError::TypeMismatch(
                if octets {
                    "octet_length requires text, character, or bytea"
                } else {
                    "length requires text, character, or bytea"
                }
                .into(),
            ));
        }
    };
    plain(Value::Int(length as i64), control)
}

fn trim(
    args: &[Value],
    start: bool,
    end: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if args.is_empty() || args.len() > 2 {
        return Err(SQLError::TypeMismatch("trim takes 1-2 args".into()));
    }
    if args.iter().any(|arg| matches!(arg, Value::Null)) {
        return plain(Value::Null, control);
    }
    if let [value, set] = args {
        if let (Some(value), Some(set)) = (
            binary_payload(value, control)?,
            binary_payload(set, control)?,
        ) {
            let mut remove = [false; 256];
            for &byte in set.bytes() {
                control.check()?;
                remove[usize::from(byte)] = true;
            }
            let mut bytes = value.bytes();
            if start {
                while let Some((&byte, tail)) = bytes.split_first() {
                    control.check()?;
                    if !remove[usize::from(byte)] {
                        break;
                    }
                    bytes = tail;
                }
            }
            if end {
                while let Some((&byte, head)) = bytes.split_last() {
                    control.check()?;
                    if !remove[usize::from(byte)] {
                        break;
                    }
                    bytes = head;
                }
            }
            return byte_parts(&[bytes], control);
        }
    }
    let source = value_to_string_with_control(&args[0], control)?;
    let set = args
        .get(1)
        .map(|value| value_to_string_with_control(value, control))
        .transpose()?;
    let matches = |character: char| -> Result<bool> {
        control.check()?;
        if let Some(set) = &set {
            for candidate in set.chars() {
                control.check()?;
                if character == candidate {
                    return Ok(true);
                }
            }
            Ok(false)
        } else {
            Ok(character == ' ')
        }
    };
    let mut first = 0;
    let mut last = source.len();
    if start {
        for (index, character) in source.char_indices() {
            if !matches(character)? {
                break;
            }
            first = index + character.len_utf8();
        }
    }
    if end {
        for (index, character) in source[first..].char_indices().rev() {
            if !matches(character)? {
                break;
            }
            last = first + index;
        }
    }
    string(control.copy_text(&source[first..last])?, control)
}

fn concat(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    if let [left, right] = args {
        use crate::expr::scalar_array::{concatenate_values, extend_array, ArrayEnd};
        match (left, right) {
            (Value::Array(_), Value::Array(_)) => return concatenate_values(args, control),
            (Value::Array(_), Value::Null) => return Ok(control.copy_value(left)?),
            (Value::Null, Value::Array(_)) => return Ok(control.copy_value(right)?),
            (Value::Array(_), _) => return extend_array(ArrayEnd::Back, args, control),
            (_, Value::Array(_)) => return extend_array(ArrayEnd::Front, args, control),
            _ => {}
        }
    }
    if args.iter().any(|arg| matches!(arg, Value::Null)) {
        return plain(Value::Null, control);
    }
    if let Some(value) = crate::expr::json::json_concat_with_control(args, control)? {
        return Ok(value);
    }
    // `bytea || bytea` joins the bytes; analysis reads an `unknown` operand as `bytea`, while `bytea || text` is `anytextcat`, which concatenates the output texts.
    if args.iter().all(crate::expr::datums::is_bytea) {
        let [left, right] = args else {
            return Err(SQLError::TypeMismatch(
                "bytea concatenation takes two operands".into(),
            ));
        };
        let left = binary_payload(left, control)?.expect("bytea left operand");
        let right = binary_payload(right, control)?.expect("bytea right operand");
        return byte_parts(&[left.bytes(), right.bytes()], control);
    }
    let [left, right] = args else {
        return Err(SQLError::TypeMismatch(
            "text concatenation takes two operands".into(),
        ));
    };
    let left = crate::expr::conversion::argument_text(left, control)?;
    let right = crate::expr::conversion::argument_text(right, control)?;
    concatenate_text(&left, &right, control)
}

pub(in crate::expr) fn concatenate_text(
    left: &str,
    right: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let length = left.len().saturating_add(right.len());
    crate::expr::text_size::check_varlena_size(length)?;
    let mut output = ProductionString::new(*control);
    output.reserve(length)?;
    output.push_str(left)?;
    output.push_str(right)?;
    string(output.finish()?, control)
}

fn replace(
    args: &[Value],
    collation: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if args.len() != 3 {
        return Err(SQLError::TypeMismatch("replace takes 3 args".into()));
    }
    if args.iter().any(|arg| matches!(arg, Value::Null)) {
        return plain(Value::Null, control);
    }
    let source = value_to_string_with_control(&args[0], control)?;
    let from = value_to_string_with_control(&args[1], control)?;
    if source.is_empty() || from.is_empty() {
        return string(source, control);
    }
    crate::expr::collation::string_comparison_order(collation)?;
    let to = value_to_string_with_control(&args[2], control)?;
    let mut output = crate::expr::text_size::TextBuffer::new(control);
    let mut previous = 0;
    for (index, matched) in source.match_indices(from.as_str()) {
        control.check()?;
        output.push_str(&source[previous..index])?;
        output.push_str(&to)?;
        previous = index + matched.len();
    }
    output.push_str(&source[previous..])?;
    string(output.finish()?, control)
}

fn substring(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    if !(2..=3).contains(&args.len()) {
        return Err(SQLError::TypeMismatch("substring takes 2-3 args".into()));
    }
    if args.iter().any(|arg| matches!(arg, Value::Null)) {
        return plain(Value::Null, control);
    }
    let start = to_i64_with_control(&args[1], control)?;
    let end = if let Some(length) = args.get(2) {
        let length = to_i64_with_control(length, control)?;
        if length < 0 {
            return Err(SQLError::Routine {
                sqlstate: "22011".into(),
                message: "negative substring length not allowed".into(),
            });
        }
        start
            .checked_add(length)
            .ok_or_else(|| out_of_range("bigint"))?
    } else {
        i64::MAX
    };
    let bounds = |count: i64| (start.clamp(1, count + 1) - 1, end.clamp(1, count + 1) - 1);
    let decoded = decode_bits(&args[0], control)?;
    let source = decoded.as_deref().unwrap_or(&args[0]);
    if let Value::BitString(source) = source {
        let (first, last) = bounds(i64::from(source.bit_len()));
        let length = u32::try_from(last - first).expect("substring clipped to the source");
        let (bits, memory) =
            crate::expr::bit_string::operators::shifted(source, first, length, control)?
                .into_parts();
        return Ok(control.finish(Value::BitString(bits), memory)?);
    }
    if end < 1 {
        return if crate::expr::datums::is_bytea(&args[0]) {
            plain(Value::Bytes(Vec::new()), control)
        } else {
            string(control.copy_text("")?, control)
        };
    }
    let binary = binary_payload(&args[0], control)?;
    let source = if binary.is_none() {
        Some(value_to_string_with_control(&args[0], control)?)
    } else {
        None
    };
    let count = match &binary {
        Some(payload) => payload.bytes().len(),
        None => character_count(source.as_ref().expect("text substring"), control)?,
    } as i64;
    let (first, last) = bounds(count);
    if let Some(payload) = binary {
        return byte_parts(
            &[&payload.bytes()[first as usize..last.max(first) as usize]],
            control,
        );
    }
    let source = source.expect("text substring");
    if last <= first {
        return string(control.copy_text("")?, control);
    }
    slice(&source, first as usize, last as usize, control)
}

fn left_or_right(
    args: &[Value],
    right: bool,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if args.len() != 2 {
        return Err(SQLError::TypeMismatch(
            if right {
                "right takes 2 args"
            } else {
                "left takes 2 args"
            }
            .into(),
        ));
    }
    if args.iter().any(|arg| matches!(arg, Value::Null)) {
        return plain(Value::Null, control);
    }
    let source = value_to_string_with_control(&args[0], control)?;
    let requested = to_i64_with_control(&args[1], control)?;
    let count = character_count(&source, control)? as i64;
    let take = if requested >= 0 {
        requested.min(count)
    } else {
        (count + requested).max(0)
    } as usize;
    let first = if right { count as usize - take } else { 0 };
    slice(&source, first, first + take, control)
}

fn slice(
    source: &str,
    first: usize,
    last: usize,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (start, end) = character_offsets(source, first, last, control)?;
    string(control.copy_text(&source[start..end])?, control)
}

fn starts_with(
    args: &[Value],
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let [source, prefix] = args else {
        return Err(SQLError::TypeMismatch("starts_with takes 2 args".into()));
    };
    if matches!(source, Value::Null) || matches!(prefix, Value::Null) {
        return plain(Value::Null, control);
    }
    collation.with_definition("string comparison", |definition| {
        if definition.deterministic {
            Ok(())
        } else {
            Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "nondeterministic collations are not supported for substring searches"
                    .into(),
            })
        }
    })?;
    let compare = |source: &[u8], prefix: &[u8]| -> Result<Produced<Value>> {
        let matches = match source.get(..prefix.len()) {
            Some(head) => uqa_core::compare_bytes_with_control(head, prefix, control)?.is_eq(),
            None => false,
        };
        plain(Value::Bool(matches), control)
    };
    if let (Value::Str(source), Value::Str(prefix)) = (source, prefix) {
        return compare(source.as_bytes(), prefix.as_bytes());
    }
    if let (Some(source), Some(prefix)) = (
        binary_payload(source, control)?,
        binary_payload(prefix, control)?,
    ) {
        return compare(source.bytes(), prefix.bytes());
    }
    let source = value_to_string_with_control(source, control)?;
    let prefix = value_to_string_with_control(prefix, control)?;
    compare(source.as_bytes(), prefix.as_bytes())
}

fn search(
    args: &[Value],
    collation: u32,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if args.len() != 2 {
        return Err(SQLError::TypeMismatch("position takes 2 args".into()));
    }
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return plain(Value::Null, control);
    }
    if let (Some(source), Some(needle)) = (
        binary_payload(&args[0], control)?,
        binary_payload(&args[1], control)?,
    ) {
        let source = source.bytes();
        let needle = needle.bytes();
        let mut position = 0;
        if needle.is_empty() {
            position = 1;
        } else {
            for (index, window) in source.windows(needle.len()).enumerate() {
                control.check()?;
                if window == needle {
                    position = index as i64 + 1;
                    break;
                }
            }
        }
        return plain(Value::Int(position), control);
    }
    crate::expr::collation::string_comparison_order(collation)?;
    let source = value_to_string_with_control(&args[0], control)?;
    let needle = value_to_string_with_control(&args[1], control)?;
    control.check()?;
    let position = if needle.is_empty() {
        1
    } else if let Some(index) = source.find(needle.as_str()) {
        character_count(&source[..index], control)? as i64 + 1
    } else {
        0
    };
    plain(Value::Int(position), control)
}

fn like(
    args: &[Value],
    insensitive: bool,
    collation: InputCollation<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if !matches!(args.len(), 2 | 3) {
        return Err(SQLError::TypeMismatch(
            if insensitive {
                "ILIKE takes 2 or 3 args"
            } else {
                "LIKE takes 2 or 3 args"
            }
            .into(),
        ));
    }
    if matches!(args[1], Value::Null) || matches!(args.get(2), Some(Value::Null)) {
        return plain(Value::Null, control);
    }
    if let Some(escape) = args.get(2) {
        // The escape rewrite runs before the strict operator, so its diagnostic precedes a NULL input.
        CompiledLikePattern::validate_escape(&args[1], escape, control)?;
    }
    if matches!(args[0], Value::Null) {
        return plain(Value::Null, control);
    }
    let matches = CompiledLikePattern::match_values(
        &args[0],
        &args[1],
        insensitive,
        args.get(2),
        collation,
        control,
    )?;
    plain(Value::Bool(matches), control)
}

fn decode_bits(value: &Value, control: &ProductionControl<'_>) -> Result<Option<Produced<Value>>> {
    match value {
        Value::Datum(datum)
            if matches!(
                crate::catalog::type_metadata::builtin_scalar_type(datum.type_oid()),
                Some(crate::ColumnType::Bit(_) | crate::ColumnType::VarBit(_))
            ) =>
        {
            Ok(Some(crate::expr::datums::read_with_control(
                datum, control,
            )?))
        }
        _ => Ok(None),
    }
}

fn byte_parts(parts: &[&[u8]], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let mut output = ProductionVec::new(*control);
    let mut length = 0usize;
    for part in parts {
        length = length.saturating_add(part.len());
        crate::expr::text_size::check_varlena_size(length)?;
    }
    output.reserve(length)?;
    for part in parts {
        for &byte in *part {
            output.push_copy(byte)?;
        }
    }
    let (bytes, memory) = output.finish()?.into_parts();
    Ok(control.finish(Value::Bytes(bytes), memory)?)
}

fn overlay(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    if !(3..=4).contains(&args.len()) {
        return Err(SQLError::TypeMismatch("overlay takes 3 or 4 args".into()));
    }
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return plain(Value::Null, control);
    }
    let integer = |value| {
        i32::try_from(to_i64_with_control(value, control)?).map_err(|_| out_of_range("integer"))
    };
    let start = integer(&args[2])?;
    if start <= 0 {
        return Err(SQLError::Routine {
            sqlstate: "22011".into(),
            message: "negative substring length not allowed".into(),
        });
    }
    let explicit = args.get(3).map(integer).transpose()?;
    let bounds = |size: usize| -> Result<(usize, usize)> {
        let length = match explicit {
            Some(n) => n,
            None => i32::try_from(size).map_err(|_| out_of_range("integer"))?,
        };
        let end = start
            .checked_add(length)
            .ok_or_else(|| out_of_range("integer"))?;
        Ok(((start - 1) as usize, (end.max(1) - 1) as usize))
    };
    if let (Some(source), Some(replacement)) = (
        binary_payload(&args[0], control)?,
        binary_payload(&args[1], control)?,
    ) {
        let source = source.bytes();
        let replacement = replacement.bytes();
        let (first, last) = bounds(replacement.len())?;
        return byte_parts(
            &[
                &source[..first.min(source.len())],
                replacement,
                &source[last.min(source.len())..],
            ],
            control,
        );
    }
    let source = decode_bits(&args[0], control)?;
    if let Value::BitString(source) = source.as_deref().unwrap_or(&args[0]) {
        let replacement = decode_bits(&args[1], control)?;
        let Value::BitString(replacement) = replacement.as_deref().unwrap_or(&args[1]) else {
            return Err(SQLError::TypeMismatch(
                "bit overlay requires two bit strings".into(),
            ));
        };
        let (first, last) = bounds(replacement.bit_len() as usize)?;
        return crate::expr::bit_string::operators::overlay(
            source,
            replacement,
            first,
            last,
            control,
        );
    }
    let text = argument_text(&args[0], control)?;
    let replacement = argument_text(&args[1], control)?;
    let size = if explicit.is_none() {
        character_count(&replacement, control)?
    } else {
        0
    };
    let (first, last) = bounds(size)?;
    let (first, last) = character_offsets(&text, first, last, control)?;
    let prefix = &text[..first];
    let suffix = &text[last..];
    let replaced = prefix.len() + replacement.len();
    crate::expr::text_size::check_varlena_size(replaced)?;
    let total = replaced + suffix.len();
    crate::expr::text_size::check_varlena_size(total)?;
    let mut output = ProductionString::new(*control);
    output.reserve(total)?;
    output.push_str(prefix)?;
    output.push_str(&replacement)?;
    output.push_str(suffix)?;
    string(output.finish()?, control)
}
