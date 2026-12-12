//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Host-based authentication records. Parsing never connects to an address or authenticates a client.

use super::{
    options::{self, Method},
    Field, Fields, Record, ServerConfigurationFiles, Token, Value,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

type Input = std::vec::IntoIter<Field>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Transport {
    Local,
    Host,
    SSL,
    NoSSL,
    GSS,
    NoGSS,
}

impl Transport {
    fn parse(input: &str) -> Result<Self, String> {
        match input {
            "local" => Ok(Self::Local),
            "host" => Ok(Self::Host),
            "hostssl" => Ok(Self::SSL),
            "hostnossl" => Ok(Self::NoSSL),
            "hostgssenc" => Ok(Self::GSS),
            "hostnogssenc" => Ok(Self::NoGSS),
            _ => Err(format!("invalid connection type \"{input}\"")),
        }
    }
}

fn single(input: &mut Input, missing: &str, multiple: &str) -> Result<Token, String> {
    let mut field = input
        .next()
        .ok_or_else(|| format!("end-of-line before {missing}"))?;
    if field.len() != 1 {
        return Err(format!("multiple values specified for {multiple}"));
    }
    Ok(field.pop().expect("single token"))
}

fn array(values: Vec<String>) -> Result<Value, String> {
    if values.is_empty() {
        return Ok(Value::Null);
    }
    uqa_core::ArrayValue::try_new(values.into_iter().map(Value::Str).collect())
        .map(Value::Array)
        .ok_or_else(|| "too many array elements".into())
}

fn names(input: &mut Input, kind: &str) -> Result<Value, String> {
    let tokens = input
        .next()
        .ok_or_else(|| format!("end-of-line before {kind} specification"))?;
    for token in &tokens {
        token.check_pattern()?;
    }
    array(tokens.into_iter().map(|t| t.text).collect())
}

pub(super) fn parse(record: Record, files: &ServerConfigurationFiles) -> Result<Fields, String> {
    let mut input = record.into_iter();
    let kind = single(&mut input, "connection type", "connection type")?.text;
    let transport = Transport::parse(&kind)?;
    let warning = (transport == Transport::SSL && !files.ssl_enabled)
        .then(|| "hostssl record cannot match because SSL is disabled".to_string());
    let databases = names(&mut input, "database")?;
    let users = names(&mut input, "role")?;
    let (address, mask) = if transport == Transport::Local {
        (Value::Null, Value::Null)
    } else {
        network(&mut input)?
    };
    let token = single(&mut input, "authentication method", "authentication type")?;
    let method = Method::parse(&token.text, transport)?;
    let Some(options) = options::parse(method, transport, input.flatten())? else {
        return Ok(Fields {
            values: Vec::new(),
            warning,
        });
    };
    Ok(Fields {
        values: vec![
            Value::Str(kind),
            databases,
            users,
            address,
            mask,
            Value::Str(method.name().into()),
            array(options)?,
        ],
        warning,
    })
}

fn network(input: &mut Input) -> Result<(Value, Value), String> {
    let address = single(input, "IP address specification", "host address")?;
    let text = address.text;
    if !address.quoted && matches!(text.as_str(), "all" | "samehost" | "samenet") {
        return Ok((Value::Str(text), Value::Null));
    }
    let (host, prefix) = text
        .split_once('/')
        .map_or((text.as_str(), None), |(addr, size)| (addr, Some(size)));
    let Some(ip) = numeric_address(host) else {
        if prefix.is_some() {
            return Err(format!(
                "specifying both host name and CIDR mask is invalid: \"{text}\""
            ));
        }
        return Ok((Value::Str(text), Value::Null));
    };
    let mask = if let Some(size) = prefix {
        size.parse::<u32>()
            .ok()
            .and_then(|n| match ip {
                IpAddr::V4(_) if n <= u32::BITS => Some(IpAddr::V4(Ipv4Addr::from(
                    !u32::MAX.checked_shr(n).unwrap_or_default(),
                ))),
                IpAddr::V6(_) if n <= u128::BITS => Some(IpAddr::V6(Ipv6Addr::from(
                    !u128::MAX.checked_shr(n).unwrap_or_default(),
                ))),
                _ => None,
            })
            .ok_or_else(|| format!("invalid CIDR mask in address \"{text}\""))?
    } else {
        let mask = single(input, "netmask specification", "netmask")?.text;
        let mask = numeric_address(&mask)
            .ok_or_else(|| format!("invalid IP mask \"{mask}\": {}", unknown_address()))?;
        if mask.is_ipv4() != ip.is_ipv4() {
            return Err("IP address and mask do not match".into());
        }
        mask
    };
    Ok((Value::Str(ip.to_string()), Value::Str(mask.to_string())))
}

/// Numeric IPv4 input also accepts the compact one-, two- and three-part forms of `inet_aton`.
/// The final component occupies every remaining byte.
fn numeric_address(text: &str) -> Option<IpAddr> {
    if let Ok(ip) = text.parse() {
        return Some(ip);
    }
    let mut rest = text;
    let mut bits = u32::BITS;
    let mut ip = 0_u32;
    loop {
        let (piece, tail) = rest
            .split_once('.')
            .map_or((rest, None), |(piece, tail)| (piece, Some(tail)));
        let part = if let Some(hex) = piece
            .strip_prefix("0x")
            .or_else(|| piece.strip_prefix("0X"))
        {
            u32::from_str_radix(hex, 16).ok()?
        } else if piece.starts_with('0') {
            u32::from_str_radix(piece, 8).ok()?
        } else {
            piece.parse::<u32>().ok()?
        };
        let Some(tail) = tail else {
            if part.checked_shr(bits).unwrap_or_default() != 0 {
                return None;
            }
            return Some(IpAddr::V4((ip | part).into()));
        };
        if bits <= u8::BITS || part > u32::from(u8::MAX) {
            return None;
        }
        bits -= u8::BITS;
        ip |= part << bits;
        rest = tail;
    }
}

/// Use the host resolver's diagnostic for an invalid numeric address without sending a DNS request.
#[cfg(all(unix, not(target_family = "wasm")))]
#[allow(unsafe_code)]
fn unknown_address() -> String {
    // SAFETY: gai_strerror returns a static NUL-terminated message for standard EAI codes.
    let message = unsafe { libc::gai_strerror(libc::EAI_NONAME) };
    if message.is_null() {
        return libc::EAI_NONAME.to_string();
    }
    // SAFETY: the pointer is non-null and the message is copied immediately.
    unsafe { std::ffi::CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(any(not(unix), target_family = "wasm"))]
fn unknown_address() -> String {
    "Unknown host".into()
}
