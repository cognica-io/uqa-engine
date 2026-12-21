//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` host address input and output. IPv4 may omit trailing octets when the supplied prefix covers them.

use super::{text_value, Produced, ProductionControl, Result, SQLError, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy)]
struct Address {
    addr: IpAddr,
    bits: u8,
}

impl Address {
    fn parse(text: &str) -> Option<Self> {
        let (host, prefix) = text
            .split_once('/')
            .map_or((text, None), |(host, prefix)| (host, Some(prefix)));
        let width = |full: u8| match prefix {
            None => Some(full),
            Some(p) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => {
                p.parse::<u8>().ok().filter(|bits| *bits <= full)
            }
            Some(_) => None,
        };
        if host.contains(':') {
            if prefix.is_some_and(|p| p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            return Some(Self {
                addr: IpAddr::V6(host.parse::<Ipv6Addr>().ok()?),
                bits: width(Ipv6Addr::BITS as u8)?,
            });
        }
        let mut bytes = [0; 4];
        let mut count = 0;
        for octet in host.split('.') {
            if octet.is_empty() || !octet.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *bytes.get_mut(count)? = octet.parse().ok()?;
            count += 1;
        }
        let bits = width(Ipv4Addr::BITS as u8)?;
        (usize::from(bits / 8) <= count).then_some(Self {
            addr: IpAddr::V4(bytes.into()),
            bits,
        })
    }

    fn format(
        self,
        show_full_prefix: bool,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>> {
        let full = if self.addr.is_ipv4() {
            Ipv4Addr::BITS
        } else {
            Ipv6Addr::BITS
        };
        let addr = Host(self.addr);
        Ok(if show_full_prefix || u32::from(self.bits) != full {
            control.format(format_args!("{addr}/{}", self.bits))?
        } else {
            control.format(format_args!("{addr}"))?
        })
    }
}

struct Host(IpAddr);

impl std::fmt::Display for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let IpAddr::V6(addr) = self.0 {
            let words = addr.segments();
            if words[..6] == [0; 6] && words[6] != 0 {
                let ipv4 = Ipv4Addr::from((u32::from(words[6]) << 16) | u32::from(words[7]));
                return write!(f, "::{ipv4}");
            }
        }
        self.0.fmt(f)
    }
}

fn address(value: &Value) -> Result<Address> {
    let (Value::Str(text) | Value::FixedChar(text)) = value else {
        return Err(SQLError::TypeMismatch(format!(
            "cannot cast {value:?} to inet"
        )));
    };
    Address::parse(text).ok_or_else(|| SQLError::Routine {
        sqlstate: "22P02".into(),
        message: format!("invalid input syntax for type inet: \"{text}\""),
    })
}

pub(super) fn cast(value: &Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    text_value(address(value)?.format(false, control)?, false, control)
}

pub(super) fn text(value: &Value, control: &ProductionControl<'_>) -> Result<Produced<String>> {
    address(value)?.format(true, control)
}

/// Compare the shared prefix in network bit order. Host bits beyond the
/// shorter prefix are immaterial and distinct address families never overlap.
pub(in crate::expr) fn predicate(
    operation: crate::catalog::operators::NetworkPredicate,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use crate::catalog::operators::NetworkPredicate as Op;
    control.check()?;
    let left = address(left)?;
    let right = address(right)?;
    let shared = u32::from(left.bits.min(right.bits));
    let overlap = match (left.addr, right.addr) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (a.to_bits() ^ b.to_bits()).leading_zeros() >= shared,
        (IpAddr::V6(a), IpAddr::V6(b)) => (a.to_bits() ^ b.to_bits()).leading_zeros() >= shared,
        _ => false,
    };
    let matches = overlap
        && match operation {
            Op::Subnet => left.bits > right.bits,
            Op::SubnetOrEqual => left.bits >= right.bits,
            Op::Supernet => left.bits < right.bits,
            Op::SupernetOrEqual => left.bits <= right.bits,
            Op::Overlap => true,
        };
    Ok(control.finish(Value::Bool(matches), control.empty_reservation())?)
}
