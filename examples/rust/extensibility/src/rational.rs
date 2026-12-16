//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A host-supplied rational type. Use the existing controlled integer
//! operations of `DecimalValue` for all parsing, reduction and formatting.

#[cfg(test)]
use uqa_engine::DatabaseStartup;

pub(super) mod order;
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Produced, ProductionControl},
    DecimalValue,
};
use uqa_engine::extensions::{
    ArtifactIdentity, ByteOutput, Deployment, ExtensionRegistry, ExtensionRegistryBuilder,
    PackageManifest, RegistryLimits, SQLExtension, TextOutput, TypeCodec, TypeContext, TypeError,
    TypeExport, TypeExportKey, TypeFormat, TypeIO, TypeImplementation, TypeLimits, TypeResult,
};

pub(crate) const ORDER_SQL: &str = include_str!("../postgresql/order.sql");
const PACKAGE: &str = "io.cognica.examples.rational";
pub(super) const TYPE: TypeExportKey = TypeExportKey(NonZeroU32::MIN);
pub(super) const FORMAT: NonZeroU32 = NonZeroU32::MIN;
const MAX_TEXT: u32 = 64 * 1024;
const LENGTH_BYTES: usize = size_of::<u32>();
const MALFORMED: &str = "invalid rational storage frame";

type Integer = Produced<DecimalValue>;

fn integer(text: &str, control: &ProductionControl<'_>) -> TypeResult<Integer> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(TypeError::Invalid("expected decimal integer"));
    }
    DecimalValue::parse_with_control(text, control)?.ok_or(TypeError::NumericOutOfRange)
}

/// Euclid's invariant is gcd(a,b) = gcd(b,a mod b). Both arguments
/// start nonnegative and the second argument decreases to zero.
fn gcd(n: &DecimalValue, d: &DecimalValue, control: &ProductionControl<'_>) -> TypeResult<Integer> {
    let mut a = n.abs_with_control(control)?;
    let mut b = d.abs_with_control(control)?;
    while !b.is_zero() {
        let remainder = a
            .checked_rem_with_control(&b, control)?
            .ok_or(TypeError::NumericOutOfRange)?;
        (a, b) = (b, remainder);
    }
    Ok(a)
}

fn normalized(
    n: &str,
    d: &str,
    control: &ProductionControl<'_>,
) -> TypeResult<[Produced<String>; 2]> {
    let numerator = integer(n, control)?;
    let denominator = integer(d, control)?;
    if denominator.is_zero() {
        return Err(TypeError::DivisionByZero);
    }
    let factor = gcd(&numerator, &denominator, control)?;
    let factor = if denominator.is_negative() {
        factor.negated_with_control(control)?
    } else {
        factor
    };
    let reduced = |value: Integer| -> TypeResult<Produced<String>> {
        // The signed gcd divides both integers exactly, so scale zero
        // discards no digits. This also reduces every zero to 0/1.
        let quotient = value
            .checked_div_to_scale_with_control(&factor, 0, control)?
            .ok_or(TypeError::NumericOutOfRange)?;
        Ok(quotient.to_canonical_string_with_control(control)?)
    };
    let result = [reduced(numerator)?, reduced(denominator)?];
    if result[0].len() + 1 + result[1].len() > MAX_TEXT as usize {
        return Err(TypeError::NumericOutOfRange);
    }
    Ok(result)
}

fn component(bytes: &[u8]) -> TypeResult<(&str, &[u8])> {
    let (length, rest) = bytes
        .split_first_chunk::<LENGTH_BYTES>()
        .ok_or(TypeError::Invalid(MALFORMED))?;
    let length =
        usize::try_from(u32::from_be_bytes(*length)).map_err(|_| TypeError::Invalid(MALFORMED))?;
    let (part, rest) = rest
        .split_at_checked(length)
        .ok_or(TypeError::Invalid(MALFORMED))?;
    Ok((
        str::from_utf8(part).map_err(|_| TypeError::Invalid(MALFORMED))?,
        rest,
    ))
}

fn components(bytes: &[u8]) -> TypeResult<(&str, &str)> {
    let (n, rest) = component(bytes)?;
    let (d, rest) = component(rest)?;
    if !rest.is_empty() {
        return Err(TypeError::Invalid(MALFORMED));
    }
    Ok((n, d))
}

pub(super) fn validated_prefix<'a>(
    bytes: &'a [u8],
    control: &ProductionControl<'_>,
) -> TypeResult<&'a [u8]> {
    let (n, rest) = component(bytes)?;
    let (d, rest) = component(rest)?;
    let [cn, cd] = normalized(n, d, control)?;
    if cn.as_str() != n || cd.as_str() != d {
        return Err(TypeError::Invalid("noncanonical rational"));
    }
    Ok(rest)
}

pub(super) fn encode(
    n: &str,
    d: &str,
    control: &ProductionControl<'_>,
    mut write: impl FnMut(&[u8]) -> TypeResult<()>,
) -> TypeResult<()> {
    for part in normalized(n, d, control)? {
        let length = u32::try_from(part.len()).map_err(|_| TypeError::NumericOutOfRange)?;
        write(&length.to_be_bytes())?;
        write(part.as_bytes())?;
    }
    Ok(())
}

pub(super) fn parse(
    text: &str,
    control: &ProductionControl<'_>,
    write: impl FnMut(&[u8]) -> TypeResult<()>,
) -> TypeResult<()> {
    let text = text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    let (n, d) = text.split_once('/').unwrap_or((text, "1"));
    encode(n, d, control, write)
}

struct Rational;

impl TypeCodec for Rational {
    fn validate(&self, ctx: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        if !validated_prefix(bytes, &ctx.production())?.is_empty() {
            return Err(TypeError::Invalid(MALFORMED));
        }
        Ok(())
    }

    fn input(&self, ctx: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        parse(text, &ctx.production(), |part| out.write(part))
    }

    fn output(&self, _: &TypeContext<'_>, bytes: &[u8], out: &mut TextOutput) -> TypeResult<()> {
        let (n, d) = components(bytes)?;
        out.write(n)?;
        out.write("/")?;
        out.write(d)
    }
}

pub(super) fn registry() -> Result<ExtensionRegistry, Box<dyn std::error::Error>> {
    let mut extension = SQLExtension::new(
        "rational",
        "1.0",
        include_str!("../postgresql/extension/rational--1.0.sql"),
    );
    extension.control.module_pathname = Some(PACKAGE.into());
    extension.control.relocatable = true;
    extension.types.push(TypeExport {
        id: TYPE,
        semantic_revision: "1".into(),
        domain: "reduced signed numerator and strictly positive denominator".into(),
        formats: vec![TypeFormat {
            number: FORMAT,
            maximum_bytes: MAX_TEXT + 2 * u32::try_from(LENGTH_BYTES)? - 1,
        }],
        writable: FORMAT,
        io: TypeIO {
            input: "rational_in".into(),
            output: "rational_out".into(),
            receive: None,
            send: None,
        },
        limits: TypeLimits {
            memory_bytes: NonZeroU32::new(16 * 1024 * 1024).unwrap(),
            text_bytes: MAX_TEXT,
            binary_bytes: None,
        },
    });
    extension.models.push(crate::series::rational_descriptor());
    let manifest = PackageManifest::new(PACKAGE, "1", vec![extension]);
    let contract = manifest
        .clone()
        .canonical_digest(RegistryLimits::default())?;
    let artifact = ArtifactIdentity::from_bytes(contract, crate::series::ARTIFACT);
    let deployment = Deployment::new(PACKAGE, artifact)
        .with_type(TYPE, TypeImplementation::new(Rational))?
        .with_model(crate::series::MODEL, crate::series::Series)?;
    Ok(ExtensionRegistryBuilder::default()
        .register(manifest)?
        .deploy(deployment)?
        .seal()?)
}

#[cfg(test)]
mod tests;
