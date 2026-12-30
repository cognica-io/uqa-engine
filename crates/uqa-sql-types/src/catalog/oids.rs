//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable identities for SQL catalog objects.

/// OIDs below `PostgreSQL`'s `FirstGenbkiObjectId` have stable assignments in
/// binary record and array headers across installations.
pub const FIRST_GENBKI_OBJECT_ID: u32 = 10_000;

/// `FirstUnpinnedObjectId`: objects `initdb` creates below this OID are pinned.
pub const FIRST_UNPINNED_OBJECT_ID: u32 = 12_000;

/// The first OID a user-created object receives (`FirstNormalObjectId`); lower OIDs belong to the system catalogs.
pub const FIRST_NORMAL_OBJECT_ID: u32 = 16_384;

struct StableOID(u64);

impl StableOID {
    const fn new(kind: &str) -> Self {
        Self(14_695_981_039_346_656_037).text(kind).byte(b':')
    }

    const fn qualified(kind: &str, schema: &str) -> Self {
        Self::new(kind).text(schema).byte(b'.')
    }

    const fn byte(self, byte: u8) -> Self {
        Self((self.0 ^ byte as u64).wrapping_mul(1_099_511_628_211))
    }

    const fn text(mut self, text: &str) -> Self {
        let mut i = 0;
        while i < text.len() {
            self = self.byte(text.as_bytes()[i]);
            i += 1;
        }
        self
    }

    const fn finish(self) -> i64 {
        FIRST_GENBKI_OBJECT_ID as i64 + (self.0 % 2_000_000_000).cast_signed()
    }
}

pub const fn stable_oid(kind: &str, name: &str) -> i64 {
    StableOID::new(kind).text(name).finish()
}

/// Decimal OID identities use the same bytes as textual formatting without allocating temporary text.
pub fn stable_numeric_oid(kind: &str, mut name: u32) -> i64 {
    let mut digits = [0_u8; 10];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (name % 10) as u8;
        name /= 10;
        if name == 0 {
            break;
        }
    }
    stable_oid_bytes(kind, digits[start..].iter().copied())
}

pub fn stable_object_oid(kind: &str, object_id: &[u8; 16]) -> i64 {
    stable_oid_bytes(kind, object_id.iter().copied())
}

pub(super) fn stable_oid_bytes(kind: &str, name: impl Iterator<Item = u8>) -> i64 {
    name.fold(StableOID::new(kind), StableOID::byte).finish()
}

pub fn schema_oid(schema: &str) -> i64 {
    match schema {
        super::PG_CATALOG_SCHEMA => 11,
        "public" => 2200,
        "information_schema" => 13_293,
        other => stable_oid("namespace", other),
    }
}

/// Generated qualified type names use the same prefix for scalar and array
/// identities. Feed the array marker directly into the stable OID calculation.
pub const fn qualified_type_oid(schema: &str, name: &str, array: bool) -> u32 {
    let prefix = StableOID::qualified("type", schema);
    let hash = if array { prefix.byte(b'_') } else { prefix };
    // StableOID::finish is positive and bounded by the generated OID range.
    hash.text(name).finish() as u32
}

pub const fn relation_oid(kind: &str, schema: &str, name: &str) -> i64 {
    StableOID::qualified(kind, schema).text(name).finish()
}

/// Include the declared inputs when a catalog entry has multiple binary overloads.
pub const fn binary_signature_oid(kind: &str, schema: &str, name: &str, inputs: [&str; 2]) -> i64 {
    StableOID::qualified(kind, schema)
        .text(name)
        .byte(b'(')
        .text(inputs[0])
        .byte(b',')
        .text(inputs[1])
        .byte(b')')
        .finish()
}

pub fn current_user_oid() -> i64 {
    uqa_core::catalog_role::RoleIdentity::BOOTSTRAP.oid
}

pub fn current_user_name() -> &'static str {
    uqa_core::catalog_role::INITIAL_ROLE_NAME
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_and_array_identities_match_qualified_catalog_names() {
        for (schema, name) in [("ag_catalog", "graphid"), ("지역", "_field")] {
            for (array, prefix) in [(false, ""), (true, "_")] {
                let qualified = format!("{schema}.{prefix}{name}");
                let expected = stable_oid("type", &qualified);
                let allocations = allocation_counter::measure(|| {
                    assert_eq!(i64::from(qualified_type_oid(schema, name, array)), expected);
                });
                assert_eq!(allocations.count_total, 0);
            }
        }
    }

    #[test]
    fn numeric_identities_preserve_decimal_hashes_without_allocating() {
        for oid in [0, 1, 9, 10, 99, 100, 16_384, 1_000_000_000, u32::MAX] {
            let expected = stable_oid("domain_array", &oid.to_string());
            let allocations = allocation_counter::measure(|| {
                assert_eq!(stable_numeric_oid("domain_array", oid), expected);
            });
            assert_eq!(allocations.count_total, 0);
        }
    }
}
