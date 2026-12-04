//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::CollationSelection;
use crate::catalog::collations::{builtin_collation_ctype, builtin_collation_name};

#[test]
fn optional_selections_preserve_installed_and_user_oids_in_four_bytes() {
    assert_eq!(size_of::<CollationSelection>(), 4);
    assert_eq!(size_of::<Option<CollationSelection>>(), 4);
    assert_eq!(
        CollationSelection::from_oid(0),
        Some(CollationSelection::INDETERMINATE)
    );
    assert_eq!(CollationSelection::INDETERMINATE.oid(), 0);
    for collation in crate::catalog::collations::system_collations() {
        let oid = collation.oid;
        let selection = CollationSelection::from_oid(oid).unwrap();
        assert_ne!(selection, CollationSelection::INDETERMINATE);
        assert_eq!(selection.oid(), oid);
        assert!(builtin_collation_name(i64::from(oid)).is_some());
        assert!(builtin_collation_ctype(oid).is_some());
    }
    for oid in [16_384, 65_535, 65_536, u32::MAX] {
        assert_eq!(CollationSelection::from_oid(oid).unwrap().oid(), oid);
    }
    for oid in [1, 99, 101, 16_383] {
        assert_eq!(CollationSelection::from_oid(oid), None, "{oid}");
    }
}

#[test]
fn selections_serialize_as_postgresql_collation_oids() {
    for oid in [
        0,
        100,
        811,
        950,
        951,
        962,
        963,
        6411,
        12362,
        13151,
        13231,
        16_384,
        u32::MAX,
    ] {
        let selection = CollationSelection::from_oid(oid).unwrap();
        let encoded = serde_json::to_string(&selection).unwrap();
        assert_eq!(encoded, oid.to_string());
        assert_eq!(
            serde_json::from_str::<CollationSelection>(&encoded).unwrap(),
            selection
        );
    }
    assert_eq!(
        serde_json::from_str::<CollationSelection>("1")
            .unwrap_err()
            .to_string(),
        "invalid collation OID 1"
    );
    assert!(serde_json::from_str::<CollationSelection>("-1").is_err());
}
