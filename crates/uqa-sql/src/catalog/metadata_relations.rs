//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 column declarations for aggregate, extension, privilege, group, and statistics catalogs.

use super::{
    schema_production::CatalogColumnType::{self, Array, Inline},
    VirtualRelation,
};
use crate::ColumnType;

macro_rules! emit_columns {
    ($visit:expr, $($name:literal => $ty:expr),* $(,)?) => {{
        $($visit($name, $ty);)*
    }};
}

pub(super) fn visit_columns(
    relation: VirtualRelation,
    visit: &mut dyn FnMut(&'static str, CatalogColumnType),
) {
    match relation {
        VirtualRelation::PgAggregate => visit_pg_aggregate_columns(visit),
        VirtualRelation::PgAvailableExtensions => visit_pg_available_extensions_columns(visit),
        VirtualRelation::PgAvailableExtensionVersions => {
            visit_pg_available_extension_versions_columns(visit);
        }
        VirtualRelation::PgInitPrivs => visit_pg_init_privs_columns(visit),
        VirtualRelation::PgSecLabel
        | VirtualRelation::PgShSecLabel
        | VirtualRelation::PgSecLabels => {
            visit("objoid", Inline(ColumnType::Oid));
            visit("classoid", Inline(ColumnType::Oid));
            if relation != VirtualRelation::PgShSecLabel {
                visit("objsubid", Inline(ColumnType::Integer));
            }
            if relation == VirtualRelation::PgSecLabels {
                visit("objtype", Inline(ColumnType::Text));
                visit("objnamespace", Inline(ColumnType::Oid));
                visit("objname", Inline(ColumnType::Text));
            }
            visit("provider", Inline(ColumnType::Text));
            visit("label", Inline(ColumnType::Text));
        }
        VirtualRelation::PgDatabaseRoleSetting => {
            emit_columns!(visit,
                "setdatabase" => Inline(ColumnType::Oid),
                "setrole" => Inline(ColumnType::Oid),
                "setconfig" => Array(ColumnType::Text),
            );
        }
        VirtualRelation::PgGroup => visit_pg_group_columns(visit),
        VirtualRelation::PgStatistic => visit_pg_statistic_columns(visit),
        VirtualRelation::PgStats => visit_pg_stats_columns(visit),
        VirtualRelation::PgStatisticExtData
        | VirtualRelation::PgStatsExt
        | VirtualRelation::PgStatsExtExprs => visit_extended_statistics(relation, visit),
        VirtualRelation::PgTimezoneNames | VirtualRelation::PgTimezoneAbbrevs => {
            if relation == VirtualRelation::PgTimezoneNames {
                visit("name", Inline(ColumnType::Text));
            }
            emit_columns!(visit,
                "abbrev" => Inline(ColumnType::Text),
                "utc_offset" => Inline(ColumnType::Interval),
                "is_dst" => Inline(ColumnType::Boolean),
            );
        }
        _ => unreachable!("metadata catalog relation"),
    }
}

fn visit_pg_aggregate_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(
        visit,
        "aggfnoid" => Inline(ColumnType::Regproc),
        "aggkind" => Inline(ColumnType::InternalChar),
        "aggnumdirectargs" => Inline(ColumnType::SmallInteger),
        "aggtransfn" => Inline(ColumnType::Regproc),
        "aggfinalfn" => Inline(ColumnType::Regproc),
        "aggcombinefn" => Inline(ColumnType::Regproc),
        "aggserialfn" => Inline(ColumnType::Regproc),
        "aggdeserialfn" => Inline(ColumnType::Regproc),
        "aggmtransfn" => Inline(ColumnType::Regproc),
        "aggminvtransfn" => Inline(ColumnType::Regproc),
        "aggmfinalfn" => Inline(ColumnType::Regproc),
        "aggfinalextra" => Inline(ColumnType::Boolean),
        "aggmfinalextra" => Inline(ColumnType::Boolean),
        "aggfinalmodify" => Inline(ColumnType::InternalChar),
        "aggmfinalmodify" => Inline(ColumnType::InternalChar),
        "aggsortop" => Inline(ColumnType::Oid),
        "aggtranstype" => Inline(ColumnType::Oid),
        "aggtransspace" => Inline(ColumnType::Integer),
        "aggmtranstype" => Inline(ColumnType::Oid),
        "aggmtransspace" => Inline(ColumnType::Integer),
        "agginitval" => Inline(ColumnType::Text),
        "aggminitval" => Inline(ColumnType::Text),
    );
}

fn visit_pg_available_extensions_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(
        visit,
        "name" => Inline(ColumnType::Name),
        "default_version" => Inline(ColumnType::Text),
        "installed_version" => Inline(ColumnType::Text),
        "comment" => Inline(ColumnType::Text),
    );
}

fn visit_pg_available_extension_versions_columns(
    visit: &mut dyn FnMut(&'static str, CatalogColumnType),
) {
    emit_columns!(
        visit,
        "name" => Inline(ColumnType::Name),
        "version" => Inline(ColumnType::Text),
        "installed" => Inline(ColumnType::Boolean),
        "superuser" => Inline(ColumnType::Boolean),
        "trusted" => Inline(ColumnType::Boolean),
        "relocatable" => Inline(ColumnType::Boolean),
        "schema" => Inline(ColumnType::Name),
        "requires" => Array(ColumnType::Name),
        "comment" => Inline(ColumnType::Text),
    );
}

fn visit_pg_init_privs_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(
        visit,
        "objoid" => Inline(ColumnType::Oid),
        "classoid" => Inline(ColumnType::Oid),
        "objsubid" => Inline(ColumnType::Integer),
        "privtype" => Inline(ColumnType::InternalChar),
        "initprivs" => Array(ColumnType::ACLItem),
    );
}

fn visit_pg_group_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(
        visit,
        "groname" => Inline(ColumnType::Name),
        "grosysid" => Inline(ColumnType::Oid),
        "grolist" => Array(ColumnType::Oid),
    );
}

fn visit_pg_statistic_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(
        visit,
        "starelid" => Inline(ColumnType::Oid),
        "staattnum" => Inline(ColumnType::SmallInteger),
        "stainherit" => Inline(ColumnType::Boolean),
        "stanullfrac" => Inline(ColumnType::Real),
        "stawidth" => Inline(ColumnType::Integer),
        "stadistinct" => Inline(ColumnType::Real),
        "stakind1" => Inline(ColumnType::SmallInteger),
        "stakind2" => Inline(ColumnType::SmallInteger),
        "stakind3" => Inline(ColumnType::SmallInteger),
        "stakind4" => Inline(ColumnType::SmallInteger),
        "stakind5" => Inline(ColumnType::SmallInteger),
        "staop1" => Inline(ColumnType::Oid),
        "staop2" => Inline(ColumnType::Oid),
        "staop3" => Inline(ColumnType::Oid),
        "staop4" => Inline(ColumnType::Oid),
        "staop5" => Inline(ColumnType::Oid),
        "stacoll1" => Inline(ColumnType::Oid),
        "stacoll2" => Inline(ColumnType::Oid),
        "stacoll3" => Inline(ColumnType::Oid),
        "stacoll4" => Inline(ColumnType::Oid),
        "stacoll5" => Inline(ColumnType::Oid),
        "stanumbers1" => Array(ColumnType::Real),
        "stanumbers2" => Array(ColumnType::Real),
        "stanumbers3" => Array(ColumnType::Real),
        "stanumbers4" => Array(ColumnType::Real),
        "stanumbers5" => Array(ColumnType::Real),
        "stavalues1" => Inline(ColumnType::AnyArray),
        "stavalues2" => Inline(ColumnType::AnyArray),
        "stavalues3" => Inline(ColumnType::AnyArray),
        "stavalues4" => Inline(ColumnType::AnyArray),
        "stavalues5" => Inline(ColumnType::AnyArray),
    );
}

fn visit_extended_statistics(
    relation: VirtualRelation,
    visit: &mut dyn FnMut(&'static str, CatalogColumnType),
) {
    use crate::ast::StatisticsKind;
    let statistics = |kind| Inline(ColumnType::Statistics(kind));
    if relation == VirtualRelation::PgStatisticExtData {
        emit_columns!(visit,
            "stxoid"=>Inline(ColumnType::Oid),
            "stxdinherit"=>Inline(ColumnType::Boolean),
            "stxdndistinct"=>statistics(StatisticsKind::NDistinct),
            "stxddependencies"=>statistics(StatisticsKind::Dependencies),
            "stxdmcv"=>statistics(StatisticsKind::MCV),
            "stxdexpr"=>CatalogColumnType::RowArray(VirtualRelation::PgStatistic),
        );
        return;
    }
    emit_columns!(visit,
        "schemaname"=>Inline(ColumnType::Name),
        "tablename"=>Inline(ColumnType::Name),
        "statistics_schemaname"=>Inline(ColumnType::Name),
        "statistics_name"=>Inline(ColumnType::Name),
        "statistics_owner"=>Inline(ColumnType::Name),
    );
    if relation == VirtualRelation::PgStatsExtExprs {
        emit_columns!(visit,
            "expr"=>Inline(ColumnType::Text),
            "inherited"=>Inline(ColumnType::Boolean),
        );
        visit_distribution(visit);
        return;
    }
    emit_columns!(visit,
        "attnames"=>Array(ColumnType::Name),
        "exprs"=>Array(ColumnType::Text),
        "kinds"=>Array(ColumnType::InternalChar),
        "inherited"=>Inline(ColumnType::Boolean),
        "n_distinct"=>statistics(StatisticsKind::NDistinct),
        "dependencies"=>statistics(StatisticsKind::Dependencies),
        "most_common_vals"=>Array(ColumnType::Text),
        "most_common_val_nulls"=>Array(ColumnType::Boolean),
        "most_common_freqs"=>Array(ColumnType::DoublePrecision),
        "most_common_base_freqs"=>Array(ColumnType::DoublePrecision),
    );
}

fn visit_pg_stats_columns(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(
        visit,
        "schemaname" => Inline(ColumnType::Name),
        "tablename" => Inline(ColumnType::Name),
        "attname" => Inline(ColumnType::Name),
        "inherited" => Inline(ColumnType::Boolean),
    );
    visit_distribution(visit);
    emit_columns!(visit,
        "range_length_histogram" => Inline(ColumnType::AnyArray),
        "range_empty_frac" => Inline(ColumnType::Real),
        "range_bounds_histogram" => Inline(ColumnType::AnyArray),
    );
}

fn visit_distribution(visit: &mut dyn FnMut(&'static str, CatalogColumnType)) {
    emit_columns!(visit,
        "null_frac" => Inline(ColumnType::Real),
        "avg_width" => Inline(ColumnType::Integer),
        "n_distinct" => Inline(ColumnType::Real),
        "most_common_vals" => Inline(ColumnType::AnyArray),
        "most_common_freqs" => Array(ColumnType::Real),
        "histogram_bounds" => Inline(ColumnType::AnyArray),
        "correlation" => Inline(ColumnType::Real),
        "most_common_elems" => Inline(ColumnType::AnyArray),
        "most_common_elem_freqs" => Array(ColumnType::Real),
        "elem_count_histogram" => Array(ColumnType::Real),
    );
}

/// Return whether `ty` has `PostgreSQL` 18 scalar ordering operators eligible for `pg_statistic` histogram bounds.
#[must_use]
pub fn pg_type_supports_scalar_histogram(ty: &ColumnType) -> bool {
    let ty = crate::catalog::domain::underlying_type(ty);
    matches!(
        ty,
        ColumnType::Boolean
            | ColumnType::SmallInteger
            | ColumnType::Integer
            | ColumnType::BigInteger
            | ColumnType::Real
            | ColumnType::DoublePrecision
            | ColumnType::Numeric { .. }
            | ColumnType::Text
            | ColumnType::Varchar(_)
            | ColumnType::Character(_)
            | ColumnType::Bpchar
            | ColumnType::Name
            | ColumnType::InternalChar
            | ColumnType::Bytea
            | ColumnType::Statistics(_)
            | ColumnType::Bit(_)
            | ColumnType::VarBit(_)
            | ColumnType::Date
            | ColumnType::Time
            | ColumnType::TimePrecision(_)
            | ColumnType::TimeTz
            | ColumnType::TimeTzPrecision(_)
            | ColumnType::Timestamp
            | ColumnType::TimestampPrecision(_)
            | ColumnType::TimestampTz
            | ColumnType::TimestampTzPrecision(_)
            | ColumnType::Interval
            | ColumnType::IntervalWithFields { .. }
            | ColumnType::Oid
            | ColumnType::Uuid
            | ColumnType::Regproc
            | ColumnType::Regprocedure
            | ColumnType::Regoper
            | ColumnType::Regoperator
            | ColumnType::Regclass
            | ColumnType::Regtype
            | ColumnType::Regnamespace
            | ColumnType::Regrole
            | ColumnType::Regcollation
            | ColumnType::Regconfig
            | ColumnType::Regdictionary
            | ColumnType::JSONB
    )
}

/// Shared eligibility predicate for `ANALYZE` comparable value counting and histogram collection.
#[must_use]
pub fn is_histogram_comparable_value(value: &uqa_core::Value, ordered_type: bool) -> bool {
    ordered_type
        && matches!(
            value,
            uqa_core::Value::Bool(_)
                | uqa_core::Value::Int(_)
                | uqa_core::Value::Float(_)
                | uqa_core::Value::Decimal(_)
                | uqa_core::Value::Str(_)
                | uqa_core::Value::FixedChar(_)
                | uqa_core::Value::Temporal(_)
                | uqa_core::Value::Bytes(_)
                | uqa_core::Value::BitString(_)
                | uqa_core::Value::JsonB(_)
        )
}

fn can_pack_varlena(ty: &ColumnType) -> bool {
    crate::catalog::type_metadata::pg_type_storage(ty) != "p"
}

// The short header includes itself in its seven-bit length.
const SHORT_VARLENA_MAX: usize = i8::MAX as usize;

/// A packed datum can follow the previous attribute without alignment padding.
pub fn pg_uses_short_header(ty: &ColumnType, stored_width: u64) -> bool {
    stored_width <= SHORT_VARLENA_MAX as u64
        && crate::catalog::type_metadata::pg_type_len(ty) == -1
        && can_pack_varlena(ty)
}

fn pack_varlena(payload: usize, can_pack: bool) -> u64 {
    let header = if payload < SHORT_VARLENA_MAX && can_pack {
        1
    } else {
        4
    };
    (payload as u64).saturating_add(header)
}

/// Return the declared `PostgreSQL` 18 fixed storage width in bytes for fixed-length types, or `None` for variable-length types.
#[must_use]
pub fn pg_fixed_type_width(ty: &ColumnType) -> Option<i32> {
    let ty = crate::catalog::domain::underlying_type(ty);
    if matches!(ty, ColumnType::Named(_)) {
        return None;
    }
    let len = crate::catalog::type_metadata::pg_type_len(ty);
    (len > 0).then(|| i32::try_from(len).ok()).flatten()
}

fn encode_datum_width_with_control(
    value: &uqa_core::Value,
    ty: &ColumnType,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<u64>, crate::SQLError> {
    encoded_width(value, ty, can_pack_varlena(ty), control)
}

fn encoded_width(
    value: &uqa_core::Value,
    ty: &ColumnType,
    can_pack: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<u64>, crate::SQLError> {
    control.check()?;
    match crate::expr::datums::encoding::encode(value, ty, None, control) {
        Ok(encoded) => Ok(Some(pack_varlena(encoded.len(), can_pack))),
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Compute `PostgreSQL` 18 on-disk datum storage width in bytes under active resource and cancellation controls.
pub fn pg_typed_value_storage_width_with_control(
    value: &uqa_core::Value,
    ty: &ColumnType,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<u64, crate::SQLError> {
    typed_width(value, ty, true, control)
}

/// Evaluated expressions produce datums before short-header tuple packing.
pub fn pg_expression_width_with_control(
    value: &uqa_core::Value,
    ty: &ColumnType,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<u64, crate::SQLError> {
    typed_width(value, ty, false, control)
}

fn typed_width(
    value: &uqa_core::Value,
    ty: &ColumnType,
    packed: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<u64, crate::SQLError> {
    control.check()?;
    if matches!(value, uqa_core::Value::Null | uqa_core::Value::Void) {
        return Ok(0);
    }
    let ty = crate::catalog::domain::underlying_type(ty);
    if matches!(ty, ColumnType::Named(_)) {
        return pg_value_storage_width_with_control(value, control);
    }
    let declared_len = crate::catalog::type_metadata::pg_type_len(ty);
    if declared_len > 0 {
        return Ok(declared_len as u64);
    }
    if declared_len == -2 {
        if let uqa_core::Value::Str(text) = value {
            // C strings include their terminator and have no varlena header.
            return Ok(text.len() as u64 + 1);
        }
    }
    let can_pack = packed && can_pack_varlena(ty);
    match (value, ty) {
        (
            uqa_core::Value::Str(text) | uqa_core::Value::FixedChar(text),
            ColumnType::Text
            | ColumnType::Varchar(_)
            | ColumnType::Character(_)
            | ColumnType::Bpchar
            | ColumnType::RefCursor
            | ColumnType::Xml
            | ColumnType::PgNodeTree,
        )
        | (uqa_core::Value::Json(text), ColumnType::JSON) => Ok(pack_varlena(text.len(), can_pack)),
        (uqa_core::Value::Bytes(bytes), ColumnType::Bytea | ColumnType::Statistics(_)) => {
            Ok(pack_varlena(bytes.len(), can_pack))
        }
        _ => Ok(encoded_width(value, ty, can_pack, control)?
            .unwrap_or_else(|| fallback_value_storage_width(value))),
    }
}

/// Compute `PostgreSQL` 18 on-disk datum storage width in bytes using the declared column type and shared physical datum encoders.
#[must_use]
pub fn pg_typed_value_storage_width(value: &uqa_core::Value, ty: &ColumnType) -> u64 {
    pg_typed_value_storage_width_with_control(
        value,
        ty,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
    .unwrap_or_else(|_| fallback_value_storage_width(value))
}

fn infer_array_element_type(array: &uqa_core::ArrayValue) -> ColumnType {
    if let Some(oid) = array.element_type_oid() {
        if let Some(scalar) = crate::catalog::type_metadata::builtin_scalar_type(oid) {
            return scalar.clone();
        }
    }
    fn first_scalar(values: &[uqa_core::Value]) -> Option<&uqa_core::Value> {
        for value in values {
            match value {
                uqa_core::Value::Null => {}
                uqa_core::Value::Array(nested) => {
                    if let Some(found) = first_scalar(nested.elements()) {
                        return Some(found);
                    }
                }
                uqa_core::Value::List(nested) => {
                    if let Some(found) = first_scalar(nested) {
                        return Some(found);
                    }
                }
                scalar => return Some(scalar),
            }
        }
        None
    }
    match first_scalar(array.elements()) {
        Some(uqa_core::Value::Bool(_)) => ColumnType::Boolean,
        Some(uqa_core::Value::Int(_)) => ColumnType::BigInteger,
        Some(uqa_core::Value::Float(_)) => ColumnType::DoublePrecision,
        Some(uqa_core::Value::Str(_) | uqa_core::Value::FixedChar(_)) => ColumnType::Text,
        Some(uqa_core::Value::Bytes(_)) => ColumnType::Bytea,
        Some(uqa_core::Value::Decimal(_)) => ColumnType::Numeric {
            precision: None,
            scale: None,
        },
        Some(uqa_core::Value::Json(_)) => ColumnType::JSON,
        Some(uqa_core::Value::JsonB(_)) => ColumnType::JSONB,
        Some(uqa_core::Value::BitString(_)) => ColumnType::VarBit(None),
        Some(uqa_core::Value::Temporal(temporal)) => match temporal {
            uqa_core::TemporalValue::Date { .. } => ColumnType::Date,
            uqa_core::TemporalValue::Time { .. } => ColumnType::Time,
            uqa_core::TemporalValue::TimeTz { .. } => ColumnType::TimeTz,
            uqa_core::TemporalValue::Timestamp { .. } => ColumnType::Timestamp,
            uqa_core::TemporalValue::TimestampTz { .. } => ColumnType::TimestampTz,
            uqa_core::TemporalValue::Interval { .. } => ColumnType::Interval,
        },
        _ => ColumnType::Integer,
    }
}

fn fallback_value_storage_width(value: &uqa_core::Value) -> u64 {
    match value {
        uqa_core::Value::Null | uqa_core::Value::Void => 0,
        uqa_core::Value::Bool(_) => 1,
        uqa_core::Value::Int(_) | uqa_core::Value::Float(_) => 8,
        uqa_core::Value::Str(text)
        | uqa_core::Value::FixedChar(text)
        | uqa_core::Value::Json(text)
        | uqa_core::Value::JsonB(text) => pack_varlena(text.len(), true),
        uqa_core::Value::Bytes(bytes) => pack_varlena(bytes.len(), true),
        uqa_core::Value::BitString(bits) => {
            pack_varlena(4usize.saturating_add(bits.as_bytes().len()), true)
        }
        uqa_core::Value::Decimal(_) => 3,
        uqa_core::Value::Temporal(temporal) => match temporal {
            uqa_core::TemporalValue::Date { .. } => 4,
            uqa_core::TemporalValue::Time { .. }
            | uqa_core::TemporalValue::Timestamp { .. }
            | uqa_core::TemporalValue::TimestampTz { .. } => 8,
            uqa_core::TemporalValue::TimeTz { .. } => 12,
            uqa_core::TemporalValue::Interval { .. } => 16,
        },
        uqa_core::Value::Array(array) => {
            let dims = array.dimensions().len();
            pack_varlena(12usize.saturating_add(dims.saturating_mul(8)), true)
        }
        uqa_core::Value::LegacyVector(vector) => {
            let elem_width = match vector.kind() {
                uqa_core::LegacyVectorKind::SmallInteger => 2u64,
                uqa_core::LegacyVectorKind::Oid => 4u64,
            };
            24u64.saturating_add((vector.elements().len() as u64).saturating_mul(elem_width))
        }
        uqa_core::Value::List(items) => {
            let elem_bytes: u64 = items.iter().map(pg_value_storage_width).sum();
            24u64.saturating_add(elem_bytes)
        }
        _ => 16,
    }
}

/// Estimate `PostgreSQL` 18 on-disk datum storage width in bytes under active resource and cancellation controls.
pub fn pg_value_storage_width_with_control(
    value: &uqa_core::Value,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<u64, crate::SQLError> {
    control.check()?;
    Ok(match value {
        uqa_core::Value::JsonB(_) => {
            encode_datum_width_with_control(value, &ColumnType::JSONB, control)?
                .unwrap_or_else(|| fallback_value_storage_width(value))
        }
        uqa_core::Value::Decimal(_) => encode_datum_width_with_control(
            value,
            &ColumnType::Numeric {
                precision: None,
                scale: None,
            },
            control,
        )?
        .unwrap_or_else(|| fallback_value_storage_width(value)),
        uqa_core::Value::Array(array) => {
            let ty = ColumnType::Array(Box::new(infer_array_element_type(array)));
            encode_datum_width_with_control(value, &ty, control)?
                .unwrap_or_else(|| fallback_value_storage_width(value))
        }
        uqa_core::Value::LegacyVector(vector) => {
            let ty = match vector.kind() {
                uqa_core::LegacyVectorKind::SmallInteger => ColumnType::Int2Vector,
                uqa_core::LegacyVectorKind::Oid => ColumnType::OidVector,
            };
            encode_datum_width_with_control(value, &ty, control)?
                .unwrap_or_else(|| fallback_value_storage_width(value))
        }
        _ => fallback_value_storage_width(value),
    })
}

/// Estimate `PostgreSQL` 18 on-disk datum storage width in bytes when a declared `ColumnType` is unavailable.
#[must_use]
pub fn pg_value_storage_width(value: &uqa_core::Value) -> u64 {
    pg_value_storage_width_with_control(value, &uqa_core::memory::ProductionControl::uncontrolled())
        .unwrap_or_else(|_| fallback_value_storage_width(value))
}

#[cfg(test)]
mod tests {
    use super::{pg_fixed_type_width, pg_typed_value_storage_width, pg_value_storage_width};
    use crate::ast::ColumnType;
    use uqa_core::{ArrayValue, DecimalValue, Value};

    #[test]
    fn varlena_numeric_and_jsonb_widths_match_postgresql_18() {
        assert_eq!(pg_fixed_type_width(&ColumnType::Integer), Some(4));
        assert_eq!(pg_fixed_type_width(&ColumnType::BigInteger), Some(8));
        assert_eq!(pg_fixed_type_width(&ColumnType::Text), None);

        assert_eq!(pg_value_storage_width(&Value::Str("a".into())), 2);
        assert_eq!(pg_value_storage_width(&Value::Str("a".repeat(101))), 102);
        assert_eq!(pg_value_storage_width(&Value::Str("a".repeat(126))), 127);
        assert_eq!(pg_value_storage_width(&Value::Str("a".repeat(127))), 131);
        assert_eq!(pg_value_storage_width(&Value::Str("y".repeat(200))), 204);
        assert_eq!(pg_value_storage_width(&Value::Bytes(vec![1, 2, 3])), 4);
        assert_eq!(pg_value_storage_width(&Value::Bytes(vec![1; 127])), 131);

        for (numeric, expected) in [
            ("NaN".to_owned(), 3),
            ("Infinity".to_owned(), 3),
            ("0".to_owned(), 3),
            (format!("0.{}", "0".repeat(63)), 3),
            (format!("0.{}", "0".repeat(64)), 5),
            ("12345.67".to_owned(), 9),
            ("0.00001".to_owned(), 5),
        ] {
            assert_eq!(
                pg_value_storage_width(&Value::Decimal(DecimalValue::parse(&numeric).unwrap())),
                expected,
                "numeric={numeric}"
            );
        }

        for (jsonb, expected) in [
            ("{}", 5),
            ("[]", 5),
            ("null", 9),
            ("true", 9),
            ("123", 17),
            ("\"abc\"", 12),
            ("{\"a\":1,\"b\":\"hello\"}", 38),
            ("[1,2,3]", 41),
            ("{\"x\":[1,true,null,{\"k\":\"v\"}]}", 59),
        ] {
            assert_eq!(
                pg_value_storage_width(&Value::JsonB(jsonb.into())),
                expected,
                "jsonb={jsonb}"
            );
            assert_eq!(
                pg_typed_value_storage_width(&Value::JsonB(jsonb.into()), &ColumnType::JSONB),
                expected,
                "typed jsonb={jsonb}"
            );
        }
        let big_jsonb = format!("\"{}\"", "a".repeat(200));
        assert_eq!(pg_value_storage_width(&Value::JsonB(big_jsonb)), 212);
        assert_eq!(pg_value_storage_width(&Value::Json("{}".into())), 3);
    }

    #[test]
    fn array_widths_match_postgresql_18_maxalign_layout() {
        let bigint_arr = ColumnType::Array(Box::new(ColumnType::BigInteger));
        let int_arr = ColumnType::Array(Box::new(ColumnType::Integer));
        let bool_arr = ColumnType::Array(Box::new(ColumnType::Boolean));
        let text_arr = ColumnType::Array(Box::new(ColumnType::Text));
        let arr = |elems: Vec<Value>| Value::Array(ArrayValue::try_new(elems).unwrap());

        let b1 = arr(vec![Value::Int(1)]);
        let b2 = arr(vec![Value::Int(1), Value::Null]);
        assert_eq!(pg_typed_value_storage_width(&b1, &bigint_arr), 29);
        assert_eq!(pg_value_storage_width(&b1), 29);
        assert_eq!(pg_typed_value_storage_width(&b2, &bigint_arr), 37);
        assert_eq!(pg_value_storage_width(&b2), 37);
        assert_eq!(
            pg_typed_value_storage_width(&arr(vec![Value::Int(1), Value::Int(2)]), &bigint_arr),
            37
        );
        assert_eq!(
            pg_typed_value_storage_width(&arr(vec![Value::Int(1), Value::Int(2)]), &int_arr),
            29
        );
        assert_eq!(
            pg_typed_value_storage_width(&arr(vec![Value::Int(1), Value::Null]), &int_arr),
            33
        );
        assert_eq!(pg_typed_value_storage_width(&arr(vec![]), &int_arr), 13);
        assert_eq!(
            pg_typed_value_storage_width(
                &arr(vec![Value::Str("a".into()), Value::Str("b".into())]),
                &text_arr,
            ),
            37
        );
        assert_eq!(
            pg_typed_value_storage_width(
                &arr(vec![
                    Value::Str("a".into()),
                    Value::Null,
                    Value::Str("bcde".into())
                ]),
                &text_arr,
            ),
            45
        );
        assert_eq!(
            pg_typed_value_storage_width(
                &arr(vec![Value::Bool(true), Value::Bool(false)]),
                &bool_arr,
            ),
            23
        );
        assert_eq!(
            pg_typed_value_storage_width(&arr(vec![Value::Bool(true), Value::Null]), &bool_arr),
            30
        );
        assert_eq!(
            pg_typed_value_storage_width(
                &arr(vec![
                    arr(vec![Value::Int(1), Value::Int(2)]),
                    arr(vec![Value::Int(3), Value::Int(4)]),
                ]),
                &int_arr,
            ),
            45
        );
    }

    #[test]
    fn controlled_width_measurement_enforces_memory_budget_and_cancellation() {
        use super::{
            is_histogram_comparable_value, pg_type_supports_scalar_histogram,
            pg_typed_value_storage_width_with_control,
        };
        let huge_jsonb = Value::JsonB(format!("{{\"k\":\"{}\"}}", "x".repeat(64 * 1024)));
        let budget = uqa_core::memory::MemoryBudget::new(4096);
        let token = uqa_core::CancellationToken::new();
        let control = uqa_core::memory::ProductionControl::new(&budget, &token, &token);
        let err =
            pg_typed_value_storage_width_with_control(&huge_jsonb, &ColumnType::JSONB, &control)
                .unwrap_err();
        assert_eq!(err.sqlstate(), Some("53200"));
        assert_eq!(budget.used(), 0);

        let ample = uqa_core::memory::MemoryBudget::new(1024 * 1024);
        token.cancel();
        let cancelled = uqa_core::memory::ProductionControl::new(&ample, &token, &token);
        let err =
            pg_typed_value_storage_width_with_control(&huge_jsonb, &ColumnType::JSONB, &cancelled)
                .unwrap_err();
        assert_eq!(err.sqlstate(), Some("57014"));
        assert_eq!(ample.used(), 0);

        assert!(pg_type_supports_scalar_histogram(&ColumnType::Integer));
        assert!(pg_type_supports_scalar_histogram(&ColumnType::Numeric {
            precision: None,
            scale: None
        }));
        assert!(!pg_type_supports_scalar_histogram(&ColumnType::Xid));
        assert!(!pg_type_supports_scalar_histogram(&ColumnType::JSON));
        assert!(is_histogram_comparable_value(
            &Value::Decimal(DecimalValue::parse("1.5").unwrap()),
            true
        ));
        assert!(!is_histogram_comparable_value(
            &Value::Json("{}".into()),
            true
        ));
    }
}
