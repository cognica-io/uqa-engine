//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Test package with separate text, storage and binary domains.

use super::*;
use sql::{SQLExtension, TypeExport, TypeFormat, TypeFunction, TypeIO, TypeLimits};
use std::num::NonZeroU32;
use uqa_core::{
    catalog_identity::DatabaseId,
    extensions::{EnvelopeError, ExtensionFrame},
    memory::{BudgetedVec, MemoryBudget, MemoryError},
    CancellationToken,
};

const PACKAGE: &str = "test.digits";
const KEY: TypeExportKey = TypeExportKey(NonZeroU32::MIN);
const LEGACY: NonZeroU32 = NonZeroU32::MIN;
const CURRENT: NonZeroU32 = NonZeroU32::new(3).unwrap();

fn identity(id: u8) -> ExtensionTypeIdentity {
    ExtensionTypeIdentity::new(DatabaseId::from_bytes([1; 16]), [id; 16]).unwrap()
}

struct Digits;

impl TypeCodec for Digits {
    fn validate(&self, context: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        let valid = match context.storage.format {
            LEGACY => bytes.iter().all(u8::is_ascii_digit),
            CURRENT => bytes.iter().all(|b| *b < 10),
            _ => false,
        };
        if bytes.is_empty() || !valid {
            return Err(TypeError::Invalid("malformed digits"));
        }
        Ok(())
    }
    fn input(&self, _: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        for digit in text.bytes() {
            out.write(&[digit
                .checked_sub(b'0')
                .ok_or(TypeError::Invalid("expected a digit"))?])?;
        }
        Ok(())
    }
    fn output(&self, ctx: &TypeContext<'_>, bytes: &[u8], out: &mut TextOutput) -> TypeResult<()> {
        if ctx.storage.format == LEGACY {
            return out.write(str::from_utf8(bytes).map_err(|_| TypeError::Invalid("encoding"))?);
        }
        for digit in bytes {
            out.write(char::from(b'0' + digit).encode_utf8(&mut [0; 4]))?;
        }
        Ok(())
    }
}

fn package(binary: bool) -> PackageManifest {
    let mut ext = SQLExtension::new("digits", "1", "");
    ext.types.push(TypeExport {
        id: KEY,
        semantic_revision: "1".into(),
        domain: "sequence of digits".into(),
        formats: vec![
            TypeFormat {
                number: LEGACY,
                maximum_bytes: 4,
            },
            TypeFormat {
                number: CURRENT,
                maximum_bytes: 6,
            },
        ],
        writable: CURRENT,
        io: TypeIO {
            input: "parse".into(),
            output: "display".into(),
            receive: binary.then(|| "receive".into()),
            send: binary.then(|| "send".into()),
        },
        limits: TypeLimits {
            memory_bytes: NonZeroU32::new(512).unwrap(),
            text_bytes: 8,
            binary_bytes: binary.then_some(7),
        },
    });
    PackageManifest::new(PACKAGE, "1", vec![ext])
}

fn artifact(manifest: &PackageManifest) -> ArtifactIdentity {
    ArtifactIdentity {
        protocol: PACKAGE_PROTOCOL,
        contract: manifest
            .clone()
            .canonical_digest(RegistryLimits::default())
            .unwrap(),
        artifact: [3; 32],
    }
}

fn build(
    manifest: PackageManifest,
    implementation: TypeImplementation,
) -> Result<ExtensionRegistry, PackageError> {
    let deployment =
        Deployment::new(PACKAGE, artifact(&manifest)).with_type(KEY, implementation)?;
    ExtensionRegistryBuilder::default()
        .deploy(deployment)?
        .register(manifest)?
        .seal()
}

fn binary_codec() -> TypeImplementation {
    TypeImplementation::new(Digits)
        .with_receive(|_, bytes, out| {
            let (len, payload) = bytes
                .split_first()
                .ok_or(TypeError::Invalid("missing length"))?;
            if usize::from(*len) != payload.len() {
                return Err(TypeError::Invalid("incorrect length"));
            }
            out.write(payload)
        })
        .with_send(|context, bytes, out| {
            out.write(&[u8::try_from(bytes.len()).unwrap()])?;
            if context.storage.format == LEGACY {
                for digit in bytes {
                    out.write(&[digit - b'0'])?;
                }
                Ok(())
            } else {
                out.write(bytes)
            }
        })
}

fn request<'a>(memory: &'a MemoryBudget, cancellation: &'a CancellationToken) -> TypeRequest<'a> {
    TypeRequest {
        memory,
        cancellation,
        typmod: None,
    }
}

#[test]
fn seal_requires_exact_coverage_and_an_attested_logical_contract() {
    let manifest = package(true);
    let mut host = artifact(&manifest);
    assert!(matches!(
        ExtensionRegistryBuilder::default()
            .register(manifest.clone())
            .unwrap()
            .seal(),
        Err(PackageError::Missing("type implementation", _))
    ));
    assert!(matches!(
        ExtensionRegistryBuilder::default()
            .deploy(
                Deployment::new(PACKAGE, host)
                    .with_type(KEY, binary_codec())
                    .unwrap()
            )
            .unwrap()
            .seal(),
        Err(PackageError::Missing("type export", _))
    ));
    assert!(matches!(
        Deployment::new(PACKAGE, host)
            .with_type(KEY, binary_codec())
            .unwrap()
            .with_type(KEY, binary_codec()),
        Err(PackageError::Duplicate("type implementation", _))
    ));
    assert!(matches!(
        build(manifest.clone(), TypeImplementation::new(Digits)),
        Err(PackageError::Invalid("type binary implementation", _))
    ));
    assert!(matches!(
        build(package(false), binary_codec()),
        Err(PackageError::Invalid("type binary implementation", _))
    ));
    host.contract[1] ^= 1;
    assert!(matches!(
        ExtensionRegistryBuilder::default()
            .register(manifest)
            .unwrap()
            .deploy(
                Deployment::new(PACKAGE, host)
                    .with_type(KEY, binary_codec())
                    .unwrap()
            )
            .unwrap()
            .seal(),
        Err(PackageError::Digest(_))
    ));
    host.protocol += 1;
    assert!(matches!(
        ExtensionRegistryBuilder::default().deploy(Deployment::new(PACKAGE, host)),
        Err(PackageError::Protocol(_))
    ));
}

#[test]
fn readable_versions_and_binary_transport_use_distinct_codecs() {
    let registry = build(package(true), binary_codec()).unwrap();
    assert_eq!(registry.artifact(PACKAGE), Some(artifact(&package(true))));
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    let memory = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let req = request(&memory, &token);
    let value = rt.input(req, "092").unwrap();
    assert_eq!(value.identity().format, CURRENT);
    assert_eq!(value.payload(), [0, 9, 2]);
    assert_eq!(&*rt.output(req, &value).unwrap(), "092");
    let wire = rt.send(req, &value).unwrap();
    assert_eq!(&wire[..], [3, 0, 9, 2]);
    assert_eq!(rt.receive(req, &wire).unwrap().payload(), value.payload());
    let mut old = BudgetedVec::new(&memory);
    old.extend_from_slice(b"092").unwrap();
    let frame = ExtensionFrame::encoded(rt.layout(LEGACY).unwrap(), old).unwrap();
    let original = rt.decode(req, frame).unwrap();
    assert_eq!(original.payload(), b"092");
    assert_eq!(&*rt.output(req, &original).unwrap(), "092");
    assert_eq!(&rt.send(req, &original).unwrap()[..], &wire[..]);
    assert!(!original.representation_cmp(&value).is_eq());
    let other = registry.type_runtime(PACKAGE, KEY, identity(3)).unwrap();
    assert!(matches!(
        other.output(req, &value),
        Err(TypeError::Frame(EnvelopeError::DifferentType))
    ));
    drop((wire, value, original));
    assert_eq!(memory.used(), 0);
}

#[test]
fn invalid_domain_and_transport_never_publish_a_payload() {
    let registry = build(package(true), binary_codec()).unwrap();
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    let memory = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let req = request(&memory, &token);
    for text in ["", "a", "-1", "10\0", "0000000", "123456789"] {
        assert!(rt.input(req, text).is_err());
        assert_eq!(memory.used(), 0);
    }
    for wire in [&[1, 10][..], &[1], &[], &[7; 8]] {
        assert!(rt.receive(req, wire).is_err());
        assert_eq!(memory.used(), 0);
    }
    let mut old = BudgetedVec::new(&memory);
    old.extend_from_slice(b"a").unwrap();
    let frame = ExtensionFrame::encoded(rt.layout(LEGACY).unwrap(), old).unwrap();
    assert!(matches!(rt.decode(req, frame), Err(TypeError::Invalid(_))));
    assert_eq!(memory.used(), 0);
    let registry = build(package(false), TypeImplementation::new(Digits)).unwrap();
    let text_only = registry.type_runtime(PACKAGE, KEY, identity(3)).unwrap();
    let value = text_only.input(req, "123").unwrap();
    assert!(matches!(
        text_only.send(req, &value),
        Err(TypeError::Missing(TypeFunction::Send))
    ));
    assert!(matches!(
        text_only.receive(req, &[1, 1]),
        Err(TypeError::Missing(TypeFunction::Receive))
    ));
}

#[test]
fn callback_limits_follow_the_statement_and_drop_partial_output() {
    let memory = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let req = request(&memory, &token);
    let mut manifest = package(false);
    manifest.extensions[0].types[0].limits.memory_bytes = NonZeroU32::MIN;
    let registry = build(manifest, TypeImplementation::new(Digits)).unwrap();
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    assert!(rt.input(req, "123").is_err());
    assert_eq!(memory.used(), 0);
    let registry = build(package(false), TypeImplementation::new(Digits)).unwrap();
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    let tiny = MemoryBudget::new(0);
    assert!(matches!(
        rt.input(request(&tiny, &token), "1"),
        Err(TypeError::Memory(MemoryError::Limit { .. }))
    ));
    token.cancel();
    assert!(matches!(rt.input(req, "123"), Err(TypeError::Cancelled(_))));
    assert_eq!(tiny.used(), 0);
    assert_eq!(memory.used(), 0);
}

#[test]
fn caught_write_errors_and_failed_callbacks_retire_partial_work() {
    let memory = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let req = request(&memory, &token);
    let codec = TypeImplementation::new(Digits)
        .with_receive(|_, bytes, out| {
            out.write(&[1])?;
            let _ = out.write(bytes);
            Ok(())
        })
        .with_send(|ctx, bytes, out| {
            out.write(bytes)?;
            ctx.cancellation.cancel();
            Ok(())
        });
    let registry = build(package(true), codec).unwrap();
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    assert!(matches!(
        rt.receive(req, &[1; 6]),
        Err(TypeError::Output(OutputError::Size(6)))
    ));
    let value = rt.input(req, "12").unwrap();
    assert!(matches!(rt.send(req, &value), Err(TypeError::Cancelled(_))));
    drop(value);
    assert_eq!(memory.used(), 0);
}

#[cfg(panic = "unwind")]
#[test]
fn panicking_extension_cannot_publish_a_result() {
    let memory = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let req = request(&memory, &token);
    let mut manifest = package(true);
    manifest.extensions[0].types[0].io.send = None;
    let codec = TypeImplementation::new(Digits).with_receive(|_, bytes, out| {
        out.write(bytes)?;
        panic!("host failure after write");
    });
    let registry = build(manifest, codec).unwrap();
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    assert!(matches!(rt.receive(req, &[1, 2]), Err(TypeError::Panic)));
    assert_eq!(memory.used(), 0);
    assert_eq!(rt.input(req, "02").unwrap().payload(), [0, 2]);
}

#[test]
fn mixed_storage_versions_resolve_before_payload_allocation() {
    use uqa_core::image_io::{decode_image, ImageOutput};
    let registry = build(package(true), binary_codec()).unwrap();
    let rt = registry.type_runtime(PACKAGE, KEY, identity(2)).unwrap();
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let req = request(&memory, &token);
    let mut image = Vec::new();
    let mut output = ImageOutput {
        writer: &mut image,
        cancellation: &token,
        written: 0,
    };
    let mut old = BudgetedVec::new(&memory);
    old.extend_from_slice(b"014").unwrap();
    let legacy = ExtensionFrame::encoded(rt.layout(LEGACY).unwrap(), old).unwrap();
    rt.decode(req, legacy)
        .unwrap()
        .write_frame(&mut output)
        .unwrap();
    rt.input(req, "256")
        .unwrap()
        .write_frame(&mut output)
        .unwrap();
    let mut reader = image.as_slice();
    let (a, b) = decode_image(&mut reader, &memory, &token, async |mut input| {
        let a = rt.read_from(req, &mut input).await?;
        let b = rt.read_from(req, &mut input).await?;
        Ok::<_, TypeError>((a, b))
    })
    .unwrap();
    assert_eq!(a.identity().format, LEGACY);
    assert_eq!(b.identity().format, CURRENT);
    assert_eq!(&*rt.output(req, &a).unwrap(), "014");
    assert_eq!(&*rt.output(req, &b).unwrap(), "256");
    drop((a, b));
    assert_eq!(memory.used(), 0);
}
