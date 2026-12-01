//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::cell::RefCell;

#[derive(Default)]
struct Notices(RefCell<Vec<SQLNotice>>);

impl RoleNotices for Notices {
    fn notice(&self, notice: SQLNotice) {
        self.0.borrow_mut().push(notice);
    }
}

#[test]
fn scram_keys_match_independent_pbkdf2_vectors_and_normalize_unicode() {
    let cancel = uqa_core::CancellationToken::new();
    let (stored, server) =
        scram_keys("catalog verifier", b"role catalog fixture", 4101, &cancel).unwrap();
    for iterations in [1, 2, 63, 64, 65, 129] {
        let reference = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(
            b"catalog verifier",
            b"role catalog fixture",
            iterations,
        );
        let expected = Hmac::<Sha256>::new_from_slice(&reference).unwrap();
        let derived = salted_hmac(
            "catalog verifier",
            b"role catalog fixture",
            iterations,
            &cancel,
        )
        .unwrap();
        assert_eq!(
            server_key(derived).finalize().into_bytes(),
            server_key(expected).finalize().into_bytes()
        );
    }
    assert_eq!(
        base64_encode(&stored),
        "oFDVAQSlNHRiYKn0CEmZ9VHQi4bEdaIYkVV3OSMsIFA="
    );
    assert_eq!(
        base64_encode(&server),
        "9prqPHk2bdVJDdwoOJdKQFuP6C4DP23fGFvp5eW0zio="
    );
    assert_eq!(
        scram_keys(
            "catalog\u{00A0}verifier",
            b"role catalog fixture",
            4101,
            &cancel
        )
        .unwrap(),
        (stored, server)
    );
    cancel.cancel();
    assert!(matches!(
        scram_keys("catalog verifier", b"role catalog fixture", 129, &cancel),
        Err(SQLError::Cancelled(_))
    ));
}

#[test]
fn assignments_preserve_encoded_secrets_and_clear_all_forms_of_empty_password() {
    let role = "settings_test";
    let settings = PasswordSettings::default();
    let notices = Notices::default();
    let cancel = uqa_core::CancellationToken::new();
    let set = |value: &str| {
        stored_password(
            role,
            &RolePassword::Value(value.to_owned()),
            settings,
            &notices,
            &cancel,
        )
        .unwrap()
    };
    let encoded = "SCRAM-SHA-256$4101:cm9sZSBjYXRhbG9nIGZpeHR1cmU=$oFDVAQSlNHRiYKn0CEmZ9VHQi4bEdaIYkVV3OSMsIFA=:9prqPHk2bdVJDdwoOJdKQFuP6C4DP23fGFvp5eW0zio=";
    assert_eq!(set(encoded).as_deref(), Some(encoded));
    let a = set("catalog verifier").unwrap();
    let b = set("catalog verifier").unwrap();
    assert!(matches!(
        Verifier::read(&a),
        Verifier::Scram {
            iterations: 4096,
            ..
        }
    ));
    assert_ne!(a, b);
    let empty = "SCRAM-SHA-256$4101:cm9sZSBjYXRhbG9nIGZpeHR1cmU=$nCiPXChMNoW9F3CeSassh7QZQ7ymcqp/mIrxNP//5aI=:2Mov0oXw4eWCz+sz0d7wnb4fhaVYu7tuMm2hkHCXj4M=";
    for value in ["", empty, &md5("", role).unwrap()] {
        assert_eq!(set(value), None);
    }
    assert_eq!(
        stored_password(role, &RolePassword::Null, settings, &notices, &cancel).unwrap(),
        None
    );
    assert_eq!(notices.0.borrow().len(), 3);
}
