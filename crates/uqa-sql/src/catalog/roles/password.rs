//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` role password verifiers and their catalog representation.

use super::{definition::RoleNotices, RoleDefinition};
use crate::{
    ast::RolePassword,
    expr::{base64_encode, decode_base64, Base64Whitespace},
    SQLError, SQLNotice,
};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use uqa_core::{memory::ProductionControl, TemporalValue};

/// Session parameters affecting future password assignments.
#[derive(Clone, Copy)]
pub struct PasswordSettings {
    pub md5: bool,
    pub iterations: u32,
    pub warn_md5: bool,
}

impl Default for PasswordSettings {
    fn default() -> Self {
        Self {
            md5: false,
            iterations: 4096,
            warn_md5: true,
        }
    }
}

enum Verifier<'a> {
    Md5,
    Scram {
        iterations: i32,
        salt: &'a str,
        server_key: [u8; 32],
    },
    Plain(&'a str),
}

impl<'a> Verifier<'a> {
    fn read(value: &'a str) -> Self {
        if is_md5(value) {
            return Self::Md5;
        }
        Self::scram(value).unwrap_or(Self::Plain(value))
    }

    fn scram(value: &'a str) -> Option<Self> {
        let (parameters, keys) = value.strip_prefix("SCRAM-SHA-256$")?.split_once('$')?;
        let (iterations, salt) = parameters.split_once(':')?;
        let (stored, server) = keys.split_once(':')?;
        // PostgreSQL accepts the signed decimal spelling produced by strtol.
        let parsed = if iterations.is_empty() {
            0
        } else {
            iterations
                .trim_start_matches(|c: char| c.is_ascii_whitespace())
                .parse::<i64>()
                .ok()?
        };
        #[allow(clippy::cast_possible_truncation)]
        // PostgreSQL assigns strtol's result to its signed int field.
        let iterations = parsed as i32;
        decode_base64(
            salt,
            Base64Whitespace::Reject,
            &ProductionControl::uncontrolled(),
            |_| Ok(()),
        )
        .ok()?;
        decode_scram_key(stored)?;
        let server_key = decode_scram_key(server)?;
        Some(Self::Scram {
            iterations,
            salt,
            server_key,
        })
    }
}

fn decode_scram_key(value: &str) -> Option<[u8; 32]> {
    let mut key = [0; 32];
    let mut length = 0;
    decode_base64(
        value,
        Base64Whitespace::Reject,
        &ProductionControl::uncontrolled(),
        |byte| {
            if let Some(slot) = key.get_mut(length) {
                *slot = byte;
            }
            length += 1;
            Ok(())
        },
    )
    .ok()?;
    (length == key.len()).then_some(key)
}

pub(super) fn is_md5(value: &str) -> bool {
    value.strip_prefix("md5").is_some_and(|digits| {
        digits.len() == 32
            && digits
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn md5(password: &str, role: &str) -> Result<String, SQLError> {
    let mut input = Vec::with_capacity(password.len() + role.len());
    input.extend_from_slice(password.as_bytes());
    input.extend_from_slice(role.as_bytes());
    let digest = crate::expr::md5_hex_with_control(&input, &ProductionControl::uncontrolled())?
        .into_parts()
        .0;
    Ok(format!("md5{digest}"))
}

fn salted_hmac(
    password: &str,
    salt: &[u8],
    iterations: u32,
    cancel: &uqa_core::CancellationToken,
) -> Result<Hmac<Sha256>, SQLError> {
    cancel.check()?;
    // PostgreSQL retains the original bytes when the input cannot be SASLprepped.
    let normalized = stringprep::saslprep(password).unwrap_or(std::borrow::Cow::Borrowed(password));
    // SCRAM Hi() derives one SHA-256 block. Poll between groups of rounds so a running statement can be cancelled without changing the stored verifier.
    let password_key =
        Hmac::<Sha256>::new_from_slice(normalized.as_bytes()).expect("HMAC accepts any key length");
    let mut first = password_key.clone();
    first.update(salt);
    first.update(&1_u32.to_be_bytes());
    let mut previous = first.finalize().into_bytes();
    let mut salted = previous;
    for round in 1..iterations {
        if round % 64 == 0 {
            cancel.check()?;
        }
        let mut next = password_key.clone();
        next.update(&previous);
        previous = next.finalize().into_bytes();
        for (byte, value) in salted.iter_mut().zip(&previous) {
            *byte ^= value;
        }
    }
    cancel.check()?;
    Ok(Hmac::<Sha256>::new_from_slice(&salted).expect("HMAC accepts a SHA-256 key"))
}

fn server_key(mut keyed: Hmac<Sha256>) -> Hmac<Sha256> {
    keyed.update(b"Server Key");
    keyed
}

fn scram_keys(
    password: &str,
    salt: &[u8],
    iterations: u32,
    cancel: &uqa_core::CancellationToken,
) -> Result<([u8; 32], [u8; 32]), SQLError> {
    let keyed = salted_hmac(password, salt, iterations, cancel)?;
    let mut client = keyed.clone();
    client.update(b"Client Key");
    let stored = Sha256::digest(client.finalize().into_bytes()).into();
    Ok((stored, server_key(keyed).finalize().into_bytes().into()))
}

fn new_scram(
    password: &str,
    iterations: u32,
    cancel: &uqa_core::CancellationToken,
) -> Result<String, SQLError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt)
        .map_err(|error| SQLError::Internal(format!("generate SCRAM salt: {error}")))?;
    let (stored, server) = scram_keys(password, &salt, iterations, cancel)?;
    Ok(format!(
        "SCRAM-SHA-256${iterations}:{}${}:{}",
        base64_encode(&salt),
        base64_encode(&stored),
        base64_encode(&server)
    ))
}

fn stored_password(
    role: &str,
    input: &RolePassword,
    settings: PasswordSettings,
    notices: &dyn RoleNotices,
    cancel: &uqa_core::CancellationToken,
) -> Result<Option<String>, SQLError> {
    let RolePassword::Value(value) = input else {
        return Ok(None);
    };
    let kind = Verifier::read(value);
    let empty = match &kind {
        Verifier::Md5 => md5("", role)? == *value,
        Verifier::Scram {
            iterations,
            salt,
            server_key: expected,
        } => {
            let mut bytes = Vec::with_capacity(salt.len() / 4 * 3);
            decode_base64(
                salt,
                Base64Whitespace::Reject,
                &ProductionControl::uncontrolled(),
                |byte| {
                    bytes.push(byte);
                    Ok(())
                },
            )?;
            let count = u32::try_from((*iterations).max(1)).expect("positive iteration count");
            server_key(salted_hmac("", &bytes, count, cancel)?)
                .verify_slice(expected)
                .is_ok()
        }
        Verifier::Plain(text) => text.is_empty(),
    };
    if empty {
        notices.notice(SQLNotice::notice(
            "empty string is not a valid password, clearing password",
        ));
        return Ok(None);
    }
    let stored = match kind {
        Verifier::Plain(text) if settings.md5 => md5(text, role)?,
        Verifier::Plain(text) => new_scram(text, settings.iterations, cancel)?,
        Verifier::Md5 | Verifier::Scram { .. } => value.clone(),
    };
    if settings.warn_md5 && is_md5(&stored) {
        notices.notice(SQLNotice::warning("setting an MD5-encrypted password")
            .with_sqlstate("01P01")
            .with_detail("MD5 password support is deprecated and will be removed in a future release of PostgreSQL.")
            .with_hint("Refer to the PostgreSQL documentation for details about migrating to another password type."));
    }
    Ok(Some(stored))
}

impl RoleDefinition {
    /// Apply the options to the originally selected role after checking the caller's authority.
    pub fn apply_credentials(
        &mut self,
        options: &crate::ast::RoleCredentialOptions,
        settings: PasswordSettings,
        notices: &dyn RoleNotices,
        cancel: &uqa_core::CancellationToken,
    ) -> Result<(), SQLError> {
        if let Some(text) = &options.valid_until {
            let value = crate::expr::cast_value_with_type_resolution(
                &uqa_core::Value::Str(text.clone()),
                None,
                "timestamptz",
                None,
            )?;
            let uqa_core::Value::Temporal(TemporalValue::TimestampTz { postgres_micros }) = value
            else {
                return Err(SQLError::Internal(
                    "role expiration cast did not return timestamptz".into(),
                ));
            };
            self.valid_until = Some(postgres_micros);
        }
        if let Some(input) = &options.password {
            self.password = stored_password(&self.name, input, settings, notices, cancel)?;
        }
        Ok(())
    }

    pub(crate) fn validate_credentials(&self) -> Result<(), SQLError> {
        if self
            .password
            .as_ref()
            .is_some_and(|value| matches!(Verifier::read(value), Verifier::Plain(_)))
        {
            return Err(SQLError::Internal(
                "invalid stored role password verifier".into(),
            ));
        }
        if self.valid_until.is_some_and(|micros| {
            !matches!(micros, i64::MIN | i64::MAX)
                && !TemporalValue::timestamp_micros_in_range(micros)
        }) {
            return Err(SQLError::Internal(
                "invalid role expiration timestamp".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
