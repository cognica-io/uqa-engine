//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Shared host registration, checked JSON input and fixed-width codecs
//! used by the independent model packages.
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{marker::PhantomData, num::NonZeroU32};
use uqa_core::memory::MemoryReservation;
use uqa_engine::{
    extensions::{
        models::{
            Effect, FieldDomain, HostResponse, Invocation, ModelControl, ModelError,
            ModelExportKey, ModelField, ModelImplementation, ModelResult,
        },
        ArtifactIdentity, Deployment, ExtensionRegistryBuilder, PackageManifest, RegistryLimits,
    },
    DatabaseStartup,
};
use uqa_sql::{catalog::type_metadata::pg_type_oid, ColumnType};

pub(crate) fn configured(
    export: ModelExportKey,
    manifest: PackageManifest,
    implementation: impl ModelImplementation + 'static,
    code: &[u8],
) -> Result<DatabaseStartup, Box<dyn std::error::Error>> {
    let contract = manifest
        .clone()
        .canonical_digest(RegistryLimits::default())?;
    let artifact = ArtifactIdentity::from_bytes(contract, code);
    let deployed = Deployment::new(&manifest.key, artifact).with_model(export, implementation)?;
    let registry = ExtensionRegistryBuilder::default()
        .register(manifest)?
        .deploy(deployed)?
        .seal()?;
    Ok(DatabaseStartup::default().with_extensions(registry))
}

// Charge the fixed-size state until the invocation completes or is dropped.
struct Retained<T> {
    state: T,
    _charge: MemoryReservation,
}
impl<T: Invocation> Invocation for Retained<T> {
    fn resume(
        &mut self,
        response: HostResponse<'_>,
        control: &ModelControl,
    ) -> ModelResult<Effect<'_>> {
        self.state.resume(response, control)
    }
}
pub(crate) fn retain<T: Invocation + 'static>(
    state: T,
    control: &ModelControl,
) -> ModelResult<Box<dyn Invocation>> {
    Ok(Box::new(Retained {
        state,
        _charge: control.memory().reserve(size_of::<Retained<T>>())?,
    }))
}

pub(crate) const fn id(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}
pub(crate) fn field(name: &str, ty: &ColumnType) -> ModelField {
    ModelField {
        name: name.into(),
        domain: FieldDomain::Builtin(u32::try_from(pg_type_oid(ty)).unwrap()),
        nullable: false,
    }
}
pub(crate) fn integer(name: &str) -> ModelField {
    field(name, &ColumnType::BigInteger)
}

pub(crate) struct Object<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        reader.deserialize_map(OnlyMap(PhantomData))
    }
}

pub(crate) const WORD: usize = size_of::<i64>();
pub(crate) fn ordered(value: i64) -> [u8; WORD] {
    (value ^ i64::MIN).to_be_bytes()
}

pub(crate) fn signed_word(bytes: [u8; WORD]) -> i64 {
    i64::from_be_bytes(bytes) ^ i64::MIN
}
pub(crate) fn word(bytes: &[u8]) -> ModelResult<[u8; WORD]> {
    bytes
        .try_into()
        .map_err(|_| ModelError::Corrupt("invalid component width"))
}
