//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reservation aliases keep mixed-version processes on the same conflict lock.

use super::{canonical_row_key, encode_len, encode_value, ExecResult, KeyOutput, Value};
use smallvec::{smallvec, SmallVec};
use uqa_sql::expr::SQLValueCatalog;

/// Equality components shared by the stored index, statement changes, conflict arbitration and key reservations. Retain original SQL values for diagnostics and every attribute whose collation distinguishes byte strings.
pub(crate) fn index_equality_values<'a>(
    values: &'a [Value],
    collations: &uqa_sql::catalog::index::IndexKeyCollations,
    catalog: Option<&dyn SQLValueCatalog>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<std::borrow::Cow<'a, [Value]>, uqa_sql::SQLError> {
    let mut selected = std::borrow::Cow::Borrowed(values);
    for (position, oid) in collations.selected() {
        let Some(value) = values.get(position) else {
            break;
        };
        if matches!(value, Value::Null)
            || uqa_sql::catalog::collations::InputCollation::new(oid, catalog)
                .is_deterministic("index key comparison")?
        {
            continue;
        }
        let mut output = DeclaredReservation {
            bytes: uqa_core::memory::ProductionVec::new(*control),
            catalog,
            normalized: false,
        };
        super::encode_value_under_collation(value, Some(oid), &mut output, control)
            .map_err(super::sql_error)?;
        selected.to_mut()[position] = Value::Bytes(output.bytes.finish()?.into_parts().0);
    }
    Ok(selected)
}

#[cfg(test)]
pub(crate) fn canonical_row_lock_keys(values: &[Value]) -> ExecResult<SmallVec<[Vec<u8>; 4]>> {
    let mut keys = smallvec![canonical_row_key(values)?];
    keys.extend(legacy_row_lock_keys(values)?);
    Ok(keys)
}

/// Selected physical values and range fields use their SQL equality class for reservations. Observation does not invoke SQL hash support; predecessor aliases keep their original representation.
pub(crate) fn canonical_row_lock_keys_with_catalog(
    values: &[Value],
    catalog: &dyn SQLValueCatalog,
) -> ExecResult<SmallVec<[Vec<u8>; 4]>> {
    let current = comparison_key(values, Some(catalog))?;
    let mut keys = smallvec![current.bytes];
    keys.extend(legacy_row_lock_keys(values)?);
    if current.normalized {
        keys.push(canonical_row_key(values)?);
    }
    Ok(keys)
}

/// Exact equality for already admitted constraint values, without invoking SQL hash support or producing compatibility lock aliases.
pub(crate) fn canonical_constraint_key(
    values: &[Value],
    catalog: Option<&dyn SQLValueCatalog>,
) -> ExecResult<Vec<u8>> {
    Ok(comparison_key(values, catalog)?.bytes)
}

fn comparison_key<'a>(
    values: &[Value],
    catalog: Option<&'a dyn SQLValueCatalog>,
) -> ExecResult<DeclaredReservation<'a>> {
    let mut current = DeclaredReservation {
        bytes: Vec::new(),
        catalog,
        normalized: false,
    };
    encode_len(values.len(), &mut current)?;
    for value in values {
        encode_value(value, &mut current)?;
    }
    Ok(current)
}

fn legacy_row_lock_keys(values: &[Value]) -> ExecResult<SmallVec<[Vec<u8>; 3]>> {
    let mut keys = SmallVec::new();
    let mut needs_unix_alias = false;
    for format in [
        ReservationFormat::DayWrapped,
        ReservationFormat::RoundedNumeric,
        ReservationFormat::UnixMicros,
    ] {
        if matches!(format, ReservationFormat::UnixMicros) && !needs_unix_alias {
            continue;
        }
        let mut output = ReservationAlias {
            bytes: Vec::new(),
            format,
            representable: true,
            needs_unix_alias: false,
        };
        encode_len(values.len(), &mut output)?;
        for value in values {
            encode_value(value, &mut output)?;
        }
        needs_unix_alias |= output.needs_unix_alias;
        if output.representable {
            keys.push(output.bytes);
        }
    }
    Ok(keys)
}

struct DeclaredReservation<'a, O = Vec<u8>> {
    bytes: O,
    catalog: Option<&'a dyn SQLValueCatalog>,
    normalized: bool,
}

impl<O: KeyOutput> KeyOutput for DeclaredReservation<'_, O> {
    fn enum_catalog(&self) -> Option<&dyn SQLValueCatalog> {
        self.catalog
    }
    fn uses_declared_field_types(&self) -> bool {
        true
    }
    fn encoded_range_field(&mut self) {
        self.normalized = true;
    }
    fn decoded_physical_value(&mut self) {
        self.normalized = true;
    }
    fn push_byte(&mut self, value: u8) -> ExecResult<()> {
        self.bytes.push_byte(value)
    }
    fn extend_bytes(&mut self, values: &[u8]) -> ExecResult<()> {
        self.bytes.extend_bytes(values)
    }
}

#[derive(Clone, Copy)]
enum ReservationFormat {
    /// Exact numeric encoding and the original day-wrapped temporal key.
    DayWrapped,
    /// Rounded numeric text with that same day-wrapped temporal key.
    RoundedNumeric,
    /// Exact numeric encoding, Unix timestamps and minute-offset TIMETZ.
    UnixMicros,
}

struct ReservationAlias {
    bytes: Vec<u8>,
    format: ReservationFormat,
    representable: bool,
    needs_unix_alias: bool,
}

impl KeyOutput for ReservationAlias {
    fn push_byte(&mut self, value: u8) -> ExecResult<()> {
        self.bytes.push(value);
        Ok(())
    }

    fn extend_bytes(&mut self, values: &[u8]) -> ExecResult<()> {
        self.bytes.extend_from_slice(values);
        Ok(())
    }

    fn legacy_numeric_reservation(&self) -> bool {
        matches!(self.format, ReservationFormat::RoundedNumeric)
    }

    fn legacy_temporal_reservation(&self) -> bool {
        !matches!(self.format, ReservationFormat::UnixMicros)
    }
    fn unix_temporal_reservation(&self) -> bool {
        matches!(self.format, ReservationFormat::UnixMicros)
    }
    fn omit_reservation(&mut self) {
        self.representable = false;
    }
    fn encoded_temporal(&mut self, value: &uqa_core::TemporalValue) {
        self.needs_unix_alias |= matches!(
            value,
            uqa_core::TemporalValue::Timestamp { .. }
                | uqa_core::TemporalValue::TimestampTz { .. }
                | uqa_core::TemporalValue::TimeTz { .. }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uqa_core::DecimalValue;

    #[test]
    fn new_temporal_carriers_emit_only_representable_predecessor_lock_addresses() {
        for temporal in [
            uqa_core::TemporalValue::Timestamp {
                postgres_micros: 9_223_371_331_199_999_999,
            },
            uqa_core::TemporalValue::TimeTz {
                micros: 0,
                offset_seconds: 1,
            },
        ] {
            let row = [Value::Row(vec![Value::Temporal(temporal)].into())];
            let keys = canonical_row_lock_keys(&row).unwrap();
            assert_eq!(keys.as_slice(), &[canonical_row_key(&row).unwrap()]);
        }
        let row = [Value::Temporal(uqa_core::TemporalValue::Timestamp {
            postgres_micros: 0,
        })];
        let keys = canonical_row_lock_keys(&row).unwrap();
        assert_eq!(keys.len(), 4);
        assert_eq!(keys[1], keys[2]);
        assert_eq!(keys[1], keys[3]);
        assert_ne!(keys[0], keys[1]);
        // Frozen predecessor row layout: one timestamp at the Unix offset of 2000-01-01.
        let mut predecessor = vec![0, 0, 0, 0, 0, 0, 0, 1, 4, 3];
        predecessor.extend_from_slice(&946_684_800_000_000_i64.to_be_bytes());
        assert_eq!(keys[1], predecessor);
    }

    #[test]
    fn numeric_lock_alias_retains_predecessor_bytes_without_weakening_equality() {
        for (value, displayed) in [
            (0.1, "0.1"),
            (9_223_372_036_854_774_784_i64 as f64, "9223372036854775000"),
        ] {
            let values = [Value::Row(vec![Value::Float(value)].into())];
            let [exact, previous, legacy]: [_; 3] = canonical_row_lock_keys(&values)
                .unwrap()
                .into_vec()
                .try_into()
                .unwrap();
            assert_eq!(exact, previous);
            let predecessor = canonical_row_key(&[Value::Row(
                vec![Value::Decimal(DecimalValue::parse(displayed).unwrap())].into(),
            )])
            .unwrap();
            assert_eq!(legacy, predecessor);
            assert_eq!(exact, canonical_row_key(&values).unwrap());
            assert_ne!(exact, legacy);
        }
        for value in [
            Value::Int(1),
            Value::Float(-0.0),
            Value::Float(f64::NAN),
            Value::Float(f64::INFINITY),
        ] {
            let [exact, previous, legacy]: [_; 3] = canonical_row_lock_keys(&[value])
                .unwrap()
                .into_vec()
                .try_into()
                .unwrap();
            assert_eq!(exact, previous);
            assert_eq!(exact, legacy);
        }
    }

    #[test]
    fn composite_lock_aliases_retain_both_numeric_and_temporal_predecessors() {
        let row = [Value::Row(
            vec![
                Value::Float(0.1),
                Value::Temporal(uqa_core::TemporalValue::TimeTz {
                    micros: 46_800_000_000,
                    offset_seconds: 3600,
                }),
            ]
            .into(),
        )];
        let [current, previous, legacy, _unix] =
            canonical_row_lock_keys(&row).unwrap().into_inner().unwrap();
        let predecessor = |decimal: &[u8]| {
            // Frozen predecessor layout: one row, two fields, finite numeric text and day-wrapped TIMETZ.
            let mut bytes = vec![0, 0, 0, 0, 0, 0, 0, 1, 10, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0];
            bytes.extend_from_slice(&(decimal.len() as u64).to_be_bytes());
            bytes.extend_from_slice(decimal);
            bytes.extend_from_slice(&[4, 2]);
            bytes.extend_from_slice(&43_200_000_000_i128.to_be_bytes());
            bytes
        };
        assert_eq!(
            previous,
            predecessor(b"0.1000000000000000055511151231257827021181583404541015625")
        );
        assert_eq!(legacy, predecessor(b"0.1"));
        assert_eq!(current, canonical_row_key(&row).unwrap());
        assert_ne!(current, previous);
        assert_ne!(previous, legacy);
        let midnight = [Value::Temporal(uqa_core::TemporalValue::Time { micros: 0 })];
        let endpoint = [Value::Temporal(uqa_core::TemporalValue::Time {
            micros: 86_400_000_000,
        })];
        assert_ne!(
            canonical_row_key(&midnight).unwrap(),
            canonical_row_key(&endpoint).unwrap()
        );
        assert_eq!(
            canonical_row_lock_keys(&midnight).unwrap()[1],
            canonical_row_lock_keys(&endpoint).unwrap()[1]
        );
    }
}
