//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parse LDAP URLs from a file snapshot. Search components are delimited before decoding escapes.

use super::{decimal_integer_prefix, Key, LDAPScope, Options};

/// `PostgreSQL` reports the `OpenLDAP` URL parser result through `ldap_err2string`.
enum Invalid {
    Scheme,
    Enclosure,
    URL,
    Attributes,
    Scope,
    Filter,
    Extensions,
}

impl Invalid {
    fn diagnostic(self, url: &str) -> String {
        let reason = match self {
            Self::Scheme => "Time limit exceeded",
            Self::Enclosure => "Size limit exceeded",
            Self::URL => "Compare False",
            Self::Attributes => "Authentication method not supported",
            Self::Scope => "Strong(er) authentication required",
            Self::Filter => "Partial results and referral received",
            Self::Extensions => "Referral",
        };
        format!("could not parse LDAP URL \"{url}\": {reason}")
    }
}

fn decode(raw: &str) -> String {
    let mut bytes = raw.bytes();
    let mut result = Vec::with_capacity(raw.len());
    let hex = |byte: u8| char::from(byte).to_digit(16);
    while let Some(mut byte) = bytes.next() {
        if byte == b'%' {
            let Some(high) = bytes.next().and_then(hex) else {
                return String::new();
            };
            let Some(low) = bytes.next().and_then(hex) else {
                return String::new();
            };
            byte = u8::try_from(high * 16 + low).expect("two hexadecimal digits");
        }
        if byte == 0 {
            break;
        }
        result.push(byte);
    }
    String::from_utf8_lossy(&result).into_owned()
}

fn authority(input: &str, default_port: i32) -> Result<(String, i32), Invalid> {
    let (host, port) = if let Some(address) = input.strip_prefix('[') {
        let (host, rest) = address.split_once(']').ok_or(Invalid::URL)?;
        let port = match rest.split_once(':') {
            Some(("", value)) => Some(value),
            Some(_) => return Err(Invalid::URL),
            None => None,
        };
        (host, port)
    } else {
        input
            .split_once(':')
            .map_or((input, None), |(host, port)| (host, Some(port)))
    };
    let port = if let Some(port) = port {
        let text = decode(port);
        let (value, end) = decimal_integer_prefix(&text);
        if end == 0 || end != text.len() {
            return Err(Invalid::URL);
        }
        value
    } else {
        0
    };
    Ok((decode(host), if port == 0 { default_port } else { port }))
}

fn search(options: &mut Options, path: &str) -> Result<(), Invalid> {
    let mut fields = path.split('?');
    options.insert(Key::LDAPBaseDN, decode(fields.next().unwrap_or_default()));
    if let Some(raw) = fields.next().filter(|s| !s.is_empty()) {
        let decoded = decode(raw);
        let first = decoded
            .split(',')
            .find(|s| !s.is_empty())
            .ok_or(Invalid::Attributes)?;
        options.insert(Key::LDAPAttribute, first.into());
    }
    if let Some(raw) = fields.next().filter(|s| !s.is_empty()) {
        let scope = match decode(raw).to_ascii_lowercase().as_str() {
            "base" => None,
            "one" | "onelevel" => Some(LDAPScope::OneLevel),
            "sub" | "subtree" => Some(LDAPScope::Subtree),
            "subord" | "subordinate" | "children" => Some(LDAPScope::Subordinate),
            _ => return Err(Invalid::Scope),
        };
        if let Some(scope) = scope {
            options.insert(Key::LDAPScope, scope.code());
        }
    }
    if let Some(raw) = fields.next().filter(|s| !s.is_empty()) {
        let filter = decode(raw);
        if filter.is_empty() {
            return Err(Invalid::Filter);
        }
        options.insert(Key::LDAPFilter, filter);
    }
    if let Some(extensions) = fields.next() {
        if fields.next().is_some() {
            return Err(Invalid::URL);
        }
        if extensions.split(',').all(str::is_empty) {
            return Err(Invalid::Extensions);
        }
    }
    Ok(())
}

pub(super) fn apply(options: &mut Options, url: &str) -> Result<(), String> {
    let enclosed = url.strip_prefix('<');
    let raw = enclosed.unwrap_or(url);
    let raw = raw
        .split_once(':')
        .filter(|(prefix, _)| prefix.eq_ignore_ascii_case("url"))
        .map_or(raw, |(_, rest)| rest);
    let (scheme, rest) = raw
        .split_once("://")
        .ok_or_else(|| Invalid::Scheme.diagnostic(url))?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "ldap" => 389,
        "ldaps" => 636,
        "ldapi" | "pldap" | "pldaps" => {
            return Err(format!("unsupported LDAP URL scheme: {scheme}"))
        }
        _ => return Err(Invalid::Scheme.diagnostic(url)),
    };
    let rest = if enclosed.is_some() {
        rest.strip_suffix('>')
            .ok_or_else(|| Invalid::Enclosure.diagnostic(url))?
    } else {
        rest
    };
    let (server, path) = rest.split_once('/').map_or_else(
        || (rest.split('?').next().unwrap_or_default(), None),
        |(server, path)| (server, Some(path)),
    );
    let (host, port) = authority(server, default_port).map_err(|error| error.diagnostic(url))?;
    options.insert(Key::LDAPScheme, scheme);
    if !host.is_empty() {
        options.insert(Key::LDAPServer, host);
    }
    options.insert(Key::LDAPPort, port.to_string());
    options.remove(&Key::LDAPScope);
    if let Some(path) = path {
        search(options, path).map_err(|error| error.diagnostic(url))?;
    }
    Ok(())
}
