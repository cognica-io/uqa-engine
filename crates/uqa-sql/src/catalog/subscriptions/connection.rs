//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parse the `PostgreSQL` 18 connection formats without connecting or
//! consulting the host's service files, environment or password file.
//! Only an explicit, nonempty password satisfies the subscriber check.

use super::StoredSubscription;
use crate::SQLError;
use std::borrow::Cow;
use uqa_core::memory::ProductionControl;

fn syntax(cause: impl std::fmt::Display) -> SQLError {
    SQLError::Routine {
        sqlstate: "42601".into(),
        message: format!("invalid connection string syntax: {cause}\n"),
    }
}

#[derive(Default)]
struct Connection {
    password: bool,
}

impl Connection {
    fn assign(&mut self, name: &str, present: bool, uri: bool) -> Result<(), SQLError> {
        // libpq's PQconninfoOptions (fe-connect.c) and the legacy SSL spelling.
        match name {
            "password" => self.password = present,
            "service"
            | "user"
            | "passfile"
            | "channel_binding"
            | "connect_timeout"
            | "dbname"
            | "host"
            | "hostaddr"
            | "port"
            | "client_encoding"
            | "options"
            | "application_name"
            | "fallback_application_name"
            | "keepalives"
            | "keepalives_idle"
            | "keepalives_interval"
            | "keepalives_count"
            | "tcp_user_timeout"
            | "sslmode"
            | "sslnegotiation"
            | "sslcompression"
            | "sslcert"
            | "sslkey"
            | "sslcertmode"
            | "sslpassword"
            | "sslrootcert"
            | "sslcrl"
            | "sslcrldir"
            | "sslsni"
            | "requirepeer"
            | "require_auth"
            | "min_protocol_version"
            | "max_protocol_version"
            | "ssl_min_protocol_version"
            | "ssl_max_protocol_version"
            | "gssencmode"
            | "krbsrvname"
            | "gsslib"
            | "gssdelegation"
            | "replication"
            | "target_session_attrs"
            | "load_balance_hosts"
            | "scram_client_key"
            | "scram_server_key"
            | "oauth_issuer"
            | "oauth_client_id"
            | "oauth_client_secret"
            | "oauth_scope"
            | "sslkeylogfile"
            | "requiressl" => {}
            _ if uri => return Err(syntax(format!("invalid URI query parameter: \"{name}\""))),
            _ => return Err(syntax(format!("invalid connection option \"{name}\""))),
        }
        Ok(())
    }

    fn parse(source: &str, control: &ProductionControl<'_>) -> Result<Self, SQLError> {
        control.check()?;
        let mut info = Self::default();
        if let Some(uri) = source
            .strip_prefix("postgresql://")
            .or_else(|| source.strip_prefix("postgres://"))
        {
            info.uri(source, uri, control)?;
        } else {
            info.pairs(source, control)?;
        }
        Ok(info)
    }

    fn pairs(&mut self, mut rest: &str, control: &ProductionControl<'_>) -> Result<(), SQLError> {
        let space = |ch: char| ch.is_ascii_whitespace() || ch == '\u{b}';
        loop {
            rest = rest.trim_start_matches(space);
            if rest.is_empty() {
                return Ok(());
            }
            control.check()?;
            let end = rest.find(|c| space(c) || c == '=').unwrap_or(rest.len());
            let name = &rest[..end];
            rest = rest[end..]
                .trim_start_matches(space)
                .strip_prefix('=')
                .ok_or_else(|| {
                    syntax(format!(
                        "missing \"=\" after \"{name}\" in connection info string"
                    ))
                })?
                .trim_start_matches(space);
            let quoted = rest.starts_with('\'');
            if quoted {
                rest = &rest[1..];
            }
            let mut present = false;
            let mut chars = rest.chars();
            loop {
                let Some(ch) = chars.next() else {
                    if quoted {
                        return Err(syntax(
                            "unterminated quoted string in connection info string",
                        ));
                    }
                    break;
                };
                let at_end = if quoted { ch == '\'' } else { space(ch) };
                if at_end {
                    break;
                }
                if ch == '\\' {
                    present |= chars.next().is_some();
                } else {
                    present = true;
                }
            }
            rest = chars.as_str();
            self.assign(name, present, false)?;
        }
    }

    fn uri(
        &mut self,
        source: &str,
        uri: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        // libpq looks for user information up to the first slash before
        // interpreting a question mark as the query delimiter.
        let authority = uri.split_once('/').map_or(uri, |(prefix, _)| prefix);
        let _scratch = control.reserve(uri.len().saturating_mul(3))?;
        let mut rest = uri;
        if let Some((credentials, _)) = authority.split_once('@') {
            let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
            decode(user)?;
            self.password = !decode(password)?.is_empty();
            rest = &rest[credentials.len() + 1..];
        }

        // A multihost URI produces two comma-separated option values.
        // libpq decodes and checks spaces in each complete value.
        let mut hosts = String::with_capacity(rest.len());
        let mut ports = String::with_capacity(rest.len());
        loop {
            control.check()?;
            if let Some(ip) = rest.strip_prefix('[') {
                let Some((address, suffix)) = ip.split_once(']') else {
                    return Err(syntax(format!(
                        "end of string reached when looking for matching \"]\" in IPv6 host address in URI: \"{source}\""
                    )));
                };
                if address.is_empty() {
                    return Err(syntax(format!(
                        "IPv6 host address may not be empty in URI: \"{source}\""
                    )));
                }
                if let Some(invalid) = suffix
                    .chars()
                    .next()
                    .filter(|ch| !matches!(ch, ':' | '/' | '?' | ','))
                {
                    let index = source.len() - suffix.len() + 1;
                    return Err(syntax(format!(
                        "unexpected character \"{invalid}\" at position {index} in URI (expected \":\" or \"/\"): \"{source}\""
                    )));
                }
                hosts.push_str(address);
                rest = suffix;
            } else {
                let end = rest.find([':', '/', '?', ',']).unwrap_or(rest.len());
                hosts.push_str(&rest[..end]);
                rest = &rest[end..];
            }
            if let Some(port) = rest.strip_prefix(':') {
                let end = port.find(['/', '?', ',']).unwrap_or(port.len());
                ports.push_str(&port[..end]);
                rest = &port[end..];
            }
            let Some(next) = rest.strip_prefix(',') else {
                break;
            };
            hosts.push(',');
            ports.push(',');
            rest = next;
        }
        decode(&hosts)?;
        decode(&ports)?;
        let location = rest.strip_prefix('/').unwrap_or(rest);
        let (path, query) = location.split_once('?').unwrap_or((location, ""));
        decode(path)?;
        for param in query.split_terminator('&') {
            control.check()?;
            let (name, value) = param.split_once('=').ok_or_else(|| {
                syntax(format!(
                    "missing key/value separator \"=\" in URI query parameter: \"{param}\""
                ))
            })?;
            if value.contains('=') {
                return Err(syntax(format!(
                    "extra key/value separator \"=\" in URI query parameter: \"{name}\""
                )));
            }
            let name = decode(name)?;
            let value = decode(value)?;
            if name.as_ref() == b"ssl" && value.as_ref() == b"true" {
                continue;
            }
            let key =
                std::str::from_utf8(&name).map_err(|_| syntax("invalid URI query parameter"))?;
            self.assign(key, !value.is_empty(), true)?;
        }
        Ok(())
    }
}

// URI values can encode arbitrary nonzero bytes, including non-UTF-8 passwords.
fn decode(part: &str) -> Result<Cow<'_, [u8]>, SQLError> {
    let input = part.trim_start_matches(' ');
    let (text, suffix) = input.split_once(' ').unwrap_or((input, ""));
    let check_suffix = || {
        if suffix.trim_matches(' ').is_empty() {
            Ok(())
        } else {
            Err(syntax(format!(
                "unexpected spaces found in \"{part}\", use percent-encoded spaces (%20) instead"
            )))
        }
    };
    if !text.contains('%') {
        check_suffix()?;
        return Ok(Cow::Borrowed(text.as_bytes()));
    }
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let mut digit = || {
            bytes
                .next()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or_else(|| syntax(format!("invalid percent-encoded token: \"{part}\"")))
        };
        let number = digit()? * 16 + digit()?;
        if number == 0 {
            return Err(syntax(format!(
                "forbidden value %00 in percent-encoded value: \"{part}\""
            )));
        }
        decoded.push(u8::try_from(number).expect("two hexadecimal digits"));
    }
    check_suffix()?;
    Ok(Cow::Owned(decoded))
}

impl StoredSubscription {
    pub fn validate_connection(
        &self,
        require_password: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let info = Connection::parse(&self.connection, control)?;
        if require_password && self.password_required && !info.password {
            return Err(SQLError::Diagnostic {
                sqlstate: "2F003".into(),
                message: "password is required".into(),
                detail: Some(
                    "Non-superusers must provide a password in the connection string.".into(),
                ),
                hint: None,
            });
        }
        Ok(())
    }
}
