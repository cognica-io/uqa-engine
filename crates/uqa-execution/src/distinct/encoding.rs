//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Canonical SQL equality encoding and borrowed-row hashing.

use std::borrow::Borrow;
use std::hash::{BuildHasher, Hasher};

use smallvec::{Array, SmallVec};
use uqa_core::{
    memory::{BudgetedVec, Produced, ProductionControl, ProductionVec},
    DecimalValue, TemporalValue, Value,
};
use uqa_storage::read_control::StorageReadControl;

mod btree;
mod output;
pub use btree::btree_input_binary_key_with_catalog_and_control;
pub(crate) use btree::btree_input_key_with_collation_and_control;
mod ranges;
mod record_images;
mod reservations;
mod traversal;
use output::{BudgetedOutput, KeyOutput};
pub use record_images::record_image_key_with_catalog_and_control;
pub(crate) use reservations::{
    canonical_constraint_key, canonical_row_lock_keys_with_catalog, key_equality_values,
};
use traversal::{Children, Frames, KeyField};

use crate::{ExecError, ExecResult};

pub(crate) type EncodedKey = SmallVec<[u8; 64]>;

/// Hash a borrowed positional SQL row in its canonical equality domain.
///
/// This streams encoded components straight into the caller's hasher, so it
/// does not allocate or construct an intermediate byte key. Hash collisions
/// remain possible; callers must verify complete [`Value`] equality before
/// reusing an existing row or group.
pub fn hash_canonical_row<'a, S: BuildHasher>(
    build_hasher: &S,
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
) -> ExecResult<u64> {
    hash_canonical_row_with_enum_catalog(build_hasher, values, None)
}

/// Hash SQL keys with the statement's enum identity catalog. Raw enum OIDs and
/// admitted labels share one encoding without calling their output function.
pub fn hash_canonical_row_with_enum_catalog<'a, S: BuildHasher>(
    build_hasher: &S,
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> ExecResult<u64> {
    hash_typed_row_with_catalog(build_hasher, values.map(|value| (value, None)), enums)
}

/// Hash admitted values using the same selected scalar identities as exact SQL keys.
pub(crate) fn hash_typed_row_with_catalog<'a, S: BuildHasher>(
    build_hasher: &S,
    values: impl ExactSizeIterator<Item = (Option<&'a Value>, Option<&'a uqa_sql::ColumnType>)>,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> ExecResult<u64> {
    hash_collated_row_with_catalog(
        build_hasher,
        values.map(|(value, ty)| (value, ty, None)),
        catalog,
    )
}

pub(crate) fn hash_collated_row_with_catalog<'a, S: BuildHasher>(
    build_hasher: &S,
    values: impl ExactSizeIterator<
        Item = (
            Option<&'a Value>,
            Option<&'a uqa_sql::ColumnType>,
            Option<u32>,
        ),
    >,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> ExecResult<u64> {
    let mut hasher = build_hasher.build_hasher();
    encode_selected_row(values, &mut HasherOutput(&mut hasher, catalog))?;
    Ok(hasher.finish())
}

fn encode_selected_row<'a>(
    values: impl ExactSizeIterator<
        Item = (
            Option<&'a Value>,
            Option<&'a uqa_sql::ColumnType>,
            Option<u32>,
        ),
    >,
    output: &mut impl KeyOutput,
) -> ExecResult<()> {
    encode_len(values.len(), output)?;
    let control = ProductionControl::uncontrolled();
    for (value, ty, collation) in values {
        encode_selected_value(
            value.unwrap_or(&Value::Null),
            ty,
            collation,
            output,
            &control,
        )?;
    }
    Ok(())
}

/// Pack exactly two text-or-NULL values of at most three bytes each into an injective integer key. `None` selects the general collision-safe encoder for every other row.
#[inline]
pub fn try_pack_compact_text_pair<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
) -> Option<u64> {
    if values.len() != 2 {
        return None;
    }
    let mut values = values;
    compact_text_pair_key(values.next()?, values.next()?)
}

#[inline]
pub(crate) fn compact_text_pair_key(first: Option<&Value>, second: Option<&Value>) -> Option<u64> {
    let first = compact_text_component(first)?;
    let second = compact_text_component(second)?;
    Some(u64::from(first) << 32 | u64::from(second))
}

#[inline]
fn compact_text_component(value: Option<&Value>) -> Option<u32> {
    let bytes = match value {
        None | Some(Value::Null) => return Some(0),
        Some(Value::Str(value)) => value.as_bytes(),
        Some(_) => return None,
    };
    let packed = match bytes {
        [] => [1, 0, 0, 0],
        [first] => [2, *first, 0, 0],
        [first, second] => [3, *first, *second, 0],
        [first, second, third] => [4, *first, *second, *third],
        _ => return None,
    };
    Some(u32::from_be_bytes(packed))
}

/// Encode positional values in Core's exact equality domain used by DISTINCT and spill-backed row-key state. SQL operator coercions must precede encoding. This is an execution key, not a versioned durable storage format.
pub fn canonical_row_key(values: &[Value]) -> ExecResult<Vec<u8>> {
    encode_key(values)
}

/// Encode borrowed positional values while charging output and normalization scratch to the original read allowance. No input value is cloned; the completed byte buffer retains its reservation.
pub fn canonical_row_key_budgeted<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
    control: &StorageReadControl,
) -> ExecResult<BudgetedVec<u8>> {
    let mut output = BudgetedOutput::new(control);
    output.check()?;
    encode_len(values.len(), &mut output)?;
    for value in values {
        encode_value(value.unwrap_or(&Value::Null), &mut output)?;
    }
    output.check()?;
    Ok(output.into_values())
}

/// Produce exact SQL equality keys without repeating input or losing either cancellation owner. Physical decoding, numeric/JSONB normalization, traversal and returned bytes share the invoking allowance.
pub fn canonical_row_key_with_catalog_and_control<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, uqa_sql::SQLError> {
    canonical_typed_row_key_with_catalog_and_control(
        values.map(|value| (value, None)),
        catalog,
        control,
    )
}

/// Retain selected scalar type identities at the same equality boundary as nested record fields and array elements. Declared physical values use input-free observation; native text carriers use the same selected comparison reader as nested fields.
pub fn canonical_typed_row_key_with_catalog_and_control<'a>(
    values: impl ExactSizeIterator<Item = (Option<&'a Value>, Option<&'a uqa_sql::ColumnType>)>,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, uqa_sql::SQLError> {
    canonical_collated_row_key(
        values.map(|(value, ty)| (value, ty, None)),
        catalog,
        control,
    )
}

fn canonical_collated_row_key<'a>(
    values: impl ExactSizeIterator<
        Item = (
            Option<&'a Value>,
            Option<&'a uqa_sql::ColumnType>,
            Option<u32>,
        ),
    >,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, uqa_sql::SQLError> {
    control.check()?;
    let mut output = CatalogKeyOutput {
        values: ProductionVec::new(*control),
        enums: catalog,
        sql_hash: true,
    };
    let result = (|| {
        encode_len(values.len(), &mut output)?;
        for (value, ty, collation) in values {
            encode_selected_value(
                value.unwrap_or(&Value::Null),
                ty,
                collation,
                &mut output,
                control,
            )?;
        }
        Ok(())
    })();
    result.map_err(sql_error)?;
    Ok(output.values.finish()?)
}

fn sql_error(error: ExecError) -> uqa_sql::SQLError {
    match error {
        ExecError::SQL(error) => error,
        ExecError::Other(message) => uqa_sql::SQLError::Internal(message),
    }
}

/// Collision-free binary key encoding. Numeric values deliberately share one
/// canonical domain so `1`, `1.0`, `DECIMAL '1'`, and `TRUE` retain the same
/// equality behavior as Core values. SQL operands must first receive their selected casts. Every structural value carries
/// lengths/counts, preventing concatenation and nested-container collisions.
pub(crate) fn encode_key(values: &[Value]) -> ExecResult<Vec<u8>> {
    encode_key_borrowed(values.iter().map(Some))
}

pub(super) fn encode_key_borrowed<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
) -> ExecResult<Vec<u8>> {
    encode_key_with_enum_catalog(values, None)
}

pub(super) fn encode_key_with_enum_catalog<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> ExecResult<Vec<u8>> {
    encode_catalog_key(values, enums, false)
}

/// A selected SQL hash path observes physical values through their declared input-free reader before forming the exact spill key.
#[cfg(test)]
pub(crate) fn encode_sql_key_with_enum_catalog<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> ExecResult<Vec<u8>> {
    encode_catalog_key(values, enums, true)
}

fn encode_catalog_key<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    sql_hash: bool,
) -> ExecResult<Vec<u8>> {
    encode_typed_catalog_key(values.map(|value| (value, None, None)), enums, sql_hash)
}

pub(crate) fn encode_sql_key_with_types_and_catalog<'a>(
    values: impl ExactSizeIterator<Item = (Option<&'a Value>, Option<&'a uqa_sql::ColumnType>)>,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> ExecResult<Vec<u8>> {
    encode_sql_key_with_collations(values.map(|(value, ty)| (value, ty, None)), catalog)
}

pub(crate) fn encode_sql_key_with_collations<'a>(
    values: impl ExactSizeIterator<
        Item = (
            Option<&'a Value>,
            Option<&'a uqa_sql::ColumnType>,
            Option<u32>,
        ),
    >,
    catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
) -> ExecResult<Vec<u8>> {
    encode_typed_catalog_key(values, catalog, true)
}

fn encode_typed_catalog_key<'a>(
    values: impl ExactSizeIterator<
        Item = (
            Option<&'a Value>,
            Option<&'a uqa_sql::ColumnType>,
            Option<u32>,
        ),
    >,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    sql_hash: bool,
) -> ExecResult<Vec<u8>> {
    let estimated_capacity = encoded_key_capacity(values.len())?;
    let mut output = CatalogKeyOutput {
        values: Vec::with_capacity(estimated_capacity),
        enums,
        sql_hash,
    };
    encode_selected_row(values, &mut output)?;
    Ok(output.values)
}

struct CatalogKeyOutput<'a, O> {
    values: O,
    enums: Option<&'a dyn uqa_sql::expr::enums::EnumLabelCatalog>,
    sql_hash: bool,
}

impl<O: KeyOutput> KeyOutput for CatalogKeyOutput<'_, O> {
    fn control(&self) -> Option<&StorageReadControl> {
        self.values.control()
    }

    fn invokes_sql_hash_operator(&self) -> bool {
        self.sql_hash
    }

    fn enum_catalog(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        self.enums
    }
    fn push_byte(&mut self, value: u8) -> ExecResult<()> {
        self.values.push_byte(value)
    }
    fn extend_bytes(&mut self, values: &[u8]) -> ExecResult<()> {
        self.values.extend_bytes(values)
    }
}

/// The comparison operator selects one collation for both inputs. Hashes, spill keys and collision checks borrow that selection and the invoking statement's resources.
#[derive(Clone, Copy)]
pub(crate) struct JoinKeyContext<'a> {
    pub collations: &'a [Option<u32>],
    pub catalog: Option<&'a dyn uqa_sql::expr::SQLValueCatalog>,
    pub control: ProductionControl<'a>,
}

impl Default for JoinKeyContext<'_> {
    fn default() -> Self {
        Self {
            collations: &[],
            catalog: None,
            control: ProductionControl::uncontrolled(),
        }
    }
}

impl JoinKeyContext<'_> {
    fn collation(self, index: usize) -> Option<u32> {
        self.collations.get(index).copied().flatten()
    }

    pub(crate) fn equal(
        self,
        index: usize,
        left: &Value,
        right: &Value,
        ty: Option<&uqa_sql::ColumnType>,
    ) -> ExecResult<bool> {
        Ok(
            uqa_sql::expr::equal_selected_values_with_catalog_and_collation(
                left,
                right,
                ty,
                self.collation(index)
                    .unwrap_or(uqa_sql::catalog::collations::DEFAULT_COLLATION_OID as u32),
                &self.control,
                self.catalog,
            )?,
        )
    }
}

pub(crate) fn hash_typed_non_null_key<'a, S: BuildHasher>(
    build_hasher: &S,
    values: impl ExactSizeIterator<Item = (Option<&'a Value>, Option<&'a uqa_sql::ColumnType>)>,
    context: JoinKeyContext<'_>,
) -> ExecResult<Option<u64>> {
    let mut hasher = build_hasher.build_hasher();
    let complete = write_join_key(
        values.map(Ok),
        context,
        &mut HasherOutput(&mut hasher, context.catalog),
    )?;
    Ok(complete.then(|| hasher.finish()))
}

/// Encode a join probe key directly from physical slots. Single- and
/// two-column numeric keys stay inline, and a NULL/missing component rejects
/// the SQL equality key without allocating or cloning a `Value`.
pub(crate) fn encode_typed_non_null_key<'a>(
    values: impl ExactSizeIterator<Item = (Option<&'a Value>, Option<&'a uqa_sql::ColumnType>)>,
    context: JoinKeyContext<'_>,
) -> ExecResult<Option<EncodedKey>> {
    encode_evaluated_join_key(values.map(Ok), context)
}

pub(crate) fn encode_evaluated_join_key<'a, V: Borrow<Value>>(
    values: impl ExactSizeIterator<Item = ExecResult<(Option<V>, Option<&'a uqa_sql::ColumnType>)>>,
    context: JoinKeyContext<'_>,
) -> ExecResult<Option<EncodedKey>> {
    let mut output = CatalogKeyOutput {
        values: EncodedKey::with_capacity(encoded_key_capacity(values.len())?),
        enums: context.catalog,
        sql_hash: true,
    };
    let complete = write_join_key(values, context, &mut output)?;
    Ok(complete.then_some(output.values))
}

/// `PostgreSQL` evaluates and hashes each component before reaching the next one.
/// A strict NULL skips the remaining components after any earlier diagnostic.
fn write_join_key<'a, V: Borrow<Value>>(
    values: impl ExactSizeIterator<Item = ExecResult<(Option<V>, Option<&'a uqa_sql::ColumnType>)>>,
    context: JoinKeyContext<'_>,
    output: &mut impl KeyOutput,
) -> ExecResult<bool> {
    encode_len(values.len(), output)?;
    for (index, component) in values.enumerate() {
        let (value, ty) = component?;
        let value = match value.as_ref().map(Borrow::borrow) {
            None | Some(Value::Null) => return Ok(false),
            Some(value) => value,
        };
        encode_selected_value(
            value,
            ty,
            context.collation(index),
            output,
            &context.control,
        )?;
    }
    Ok(true)
}

fn encoded_key_capacity(values: usize) -> ExecResult<usize> {
    values
        .checked_mul(22)
        .and_then(|bytes| bytes.checked_add(8))
        .ok_or_else(|| encoding_error("DISTINCT key capacity overflow"))
}

impl KeyOutput for Vec<u8> {
    fn push_byte(&mut self, value: u8) -> ExecResult<()> {
        self.push(value);
        Ok(())
    }

    fn extend_bytes(&mut self, values: &[u8]) -> ExecResult<()> {
        self.extend_from_slice(values);
        Ok(())
    }
}

impl<A: Array<Item = u8>> KeyOutput for SmallVec<A> {
    fn invokes_sql_hash_operator(&self) -> bool {
        true
    }

    fn push_byte(&mut self, value: u8) -> ExecResult<()> {
        self.push(value);
        Ok(())
    }

    fn extend_bytes(&mut self, values: &[u8]) -> ExecResult<()> {
        self.extend_from_slice(values);
        Ok(())
    }
}

struct HasherOutput<'a, H: Hasher>(
    &'a mut H,
    Option<&'a dyn uqa_sql::expr::enums::EnumLabelCatalog>,
);

impl<H: Hasher> KeyOutput for HasherOutput<'_, H> {
    fn enum_catalog(&self) -> Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog> {
        self.1
    }
    fn invokes_sql_hash_operator(&self) -> bool {
        true
    }

    fn push_byte(&mut self, value: u8) -> ExecResult<()> {
        self.0.write_u8(value);
        Ok(())
    }

    fn extend_bytes(&mut self, values: &[u8]) -> ExecResult<()> {
        self.0.write(values);
        Ok(())
    }
}

fn encode_value(value: &Value, output: &mut impl KeyOutput) -> ExecResult<()> {
    let read = output.control().cloned();
    let control = read
        .as_ref()
        .map_or_else(ProductionControl::uncontrolled, |read| {
            ProductionControl::new(read.memory(), read.cancellation(), read.cancellation())
        });
    encode_value_with_control(value, output, &control)
}

fn encode_value_with_control(
    value: &Value,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    encode_value_under_collation(value, None, output, control)
}

fn encode_value_under_collation(
    value: &Value,
    collation: Option<u32>,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    let field = KeyField {
        type_oid: None,
        collation,
    };
    encode_frames_with_control(
        Some((value, field)),
        Frames::new(control.budget()),
        output,
        control,
    )
}

fn encode_array_with_control(
    array: &uqa_core::ArrayValue,
    collation: Option<u32>,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    control.check().map_err(output::resource_error)?;
    encode_array_header(array, output)?;
    let mut stack = Frames::new(control.budget());
    if !array.elements().is_empty() {
        stack.push(Children::array(array, collation))?;
    }
    encode_frames_with_control(None, stack, output, control)
}

fn encode_frames_with_control<'a>(
    mut current: Option<(&'a Value, KeyField)>,
    mut stack: Frames<'a>,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    loop {
        control.check().map_err(output::resource_error)?;
        if let Some((value, field)) = current.take() {
            if !ranges::encode_declared_range(value, field.type_oid, output, control)? {
                match value {
                    Value::Array(array) => {
                        encode_array_header(array, output)?;
                        if !array.elements().is_empty() {
                            stack.push(Children::array(array, field.collation))?;
                        }
                    }
                    Value::List(values) => {
                        output.push_byte(5)?;
                        encode_len(values.len(), output)?;
                        if !values.is_empty() {
                            stack.push(Children::Values(
                                values.iter(),
                                KeyField {
                                    type_oid: None,
                                    collation: field.collation,
                                },
                            ))?;
                        }
                    }
                    Value::Row(values) => {
                        output.push_byte(10)?;
                        encode_len(values.len(), output)?;
                        if !values.is_empty() {
                            if output.uses_declared_field_types() {
                                stack.push(Children::SQLRecord(
                                    uqa_sql::expr::SQLRecordFields::new(
                                        value,
                                        output.enum_catalog(),
                                    )?,
                                    0,
                                ))?;
                            } else {
                                stack.push(Children::Values(values.iter(), KeyField::default()))?;
                            }
                        }
                    }
                    Value::Record(fields) => {
                        output.push_byte(11)?;
                        encode_len(fields.len(), output)?;
                        if !fields.is_empty() {
                            if output.uses_declared_field_types() {
                                stack.push(Children::SQLRecord(
                                    uqa_sql::expr::SQLRecordFields::new(
                                        value,
                                        output.enum_catalog(),
                                    )?,
                                    0,
                                ))?;
                            } else {
                                stack.push(Children::Record(fields.iter()))?;
                            }
                        }
                    }
                    Value::Map(fields) => {
                        output.push_byte(6)?;
                        encode_len(fields.len(), output)?;
                        if !fields.is_empty() {
                            stack.push(Children::Map(fields.iter()))?;
                        }
                    }
                    leaf => encode_leaf(leaf, field.collation, output, control)?,
                }
            }
        }
        while let Some(children) = stack.last_mut() {
            control.check().map_err(output::resource_error)?;
            current = match children.next(output.enum_catalog(), control)? {
                Some(child) => {
                    if let Some(name) = child.name {
                        encode_bytes(name.as_bytes(), output)?;
                    }
                    Some((child.value, child.field))
                }
                None => None,
            };
            if current.is_some() {
                break;
            }
            stack.pop();
        }
        if current.is_none() {
            return control.check().map_err(output::resource_error);
        }
    }
}

fn encode_selected_value(
    value: &Value,
    ty: Option<&uqa_sql::ColumnType>,
    collation: Option<u32>,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    if let Some(ty) = ty {
        if ranges::encode_selected_range(value, ty, output, control)? {
            return Ok(());
        }
    }
    encode_value_under_collation(value, collation, output, control)
}

fn encode_array_header(
    array: &uqa_core::ArrayValue,
    output: &mut impl KeyOutput,
) -> ExecResult<()> {
    output.push_byte(12)?;
    encode_len(array.lower_bounds().len(), output)?;
    for lower_bound in array.lower_bounds() {
        output.extend_bytes(&lower_bound.to_le_bytes())?;
    }
    encode_len(array.elements().len(), output)
}

/// Encode a value without nested values; containers are framed by [`encode_value`].
fn encode_leaf(
    value: &Value,
    collation: Option<u32>,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    if let Some(catalog) = output
        .enum_catalog()
        .filter(|_| output.invokes_sql_hash_operator())
    {
        if let Some(oid) = uqa_sql::expr::enums::comparison_identity(catalog, value)? {
            output.push_byte(17)?;
            return output.extend_bytes(&oid.to_be_bytes());
        }
    }
    match value {
        Value::Extension(_) => Err(uqa_sql::SQLError::Routine {
            sqlstate: "42704".into(),
            message: "type has no defined hash operator".into(),
        }
        .into()),
        Value::Datum(datum) => {
            if output.uses_declared_field_types() {
                output.decoded_physical_value();
                let value = uqa_sql::expr::datums::read_with_value_catalog_and_control(
                    datum,
                    output.enum_catalog(),
                    control,
                )?;
                return encode_value_under_collation(&value, collation, output, control);
            }
            output.push_byte(16)?;
            output.extend_bytes(&datum.type_oid().to_be_bytes())?;
            output.extend_bytes(&datum.offset().to_be_bytes())?;
            encode_bytes(datum.bytes(), output)
        }
        Value::Null => output.push_byte(0),
        Value::Void => output.push_byte(13),
        Value::Bool(value) => {
            output.extend_bytes(&[1, 0])?;
            encode_bytes(if *value { b"1" } else { b"0" }, output)
        }
        Value::Int(value) => {
            output.extend_bytes(&[1, 0])?;
            let text = output::NumberText::new(*value)?;
            encode_bytes(text.as_bytes(), output)
        }
        Value::Float(value) => encode_float_numeric(*value, output, control),
        Value::Decimal(value) => encode_decimal_numeric(value, output, control),
        Value::Str(value) => {
            output.push_byte(2)?;
            encode_text(value, collation, output, control)
        }
        Value::FixedChar(value) => {
            output.push_byte(7)?;
            let value = uqa_core::fixed_char_comparison_text_with_control(value, control)
                .map_err(output::resource_error)?;
            encode_text(value, collation, output, control)
        }
        Value::Bytes(value) => {
            output.push_byte(3)?;
            encode_bytes(value, output)
        }
        Value::LogSequenceNumber(value) => {
            output.push_byte(24)?;
            output.extend_bytes(&value.0.to_be_bytes())
        }
        Value::TupleIdentifier(value) => {
            output.push_byte(23)?;
            output.extend_bytes(&value.to_be_bytes())
        }
        Value::BitString(value) => {
            output.push_byte(20)?;
            output.extend_bytes(&value.bit_len().to_be_bytes())?;
            encode_bytes(value.as_bytes(), output)
        }
        Value::Temporal(value) => encode_temporal(value, output),
        Value::Json(value) => {
            output.push_byte(8)?;
            encode_bytes(value.as_bytes(), output)
        }
        Value::JsonB(value) => output::encode_jsonb(value, output, control),
        Value::LegacyVector(vector) => encode_legacy_vector(vector, output),
        // Equal enum values share their type OID and immutable label key; both components are framed, so distinct values never share an encoding.
        Value::Enum(value) => {
            output.push_byte(15)?;
            output.extend_bytes(&value.type_oid().to_be_bytes())?;
            encode_bytes(value.key().as_bytes(), output)
        }
        Value::Array(_) | Value::List(_) | Value::Row(_) | Value::Record(_) | Value::Map(_) => Err(
            encoding_error("container value reached leaf DISTINCT key encoding"),
        ),
    }
}

fn encode_legacy_vector(
    vector: &uqa_core::LegacyVectorValue,
    output: &mut impl KeyOutput,
) -> ExecResult<()> {
    if output.invokes_sql_hash_operator() {
        uqa_sql::expr::validate_legacy_vector_comparison(vector)?;
    }
    output.push_byte(14)?;
    vector.write_comparison_key(|bytes| output.extend_bytes(bytes))
}

fn encode_decimal_numeric(
    value: &DecimalValue,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    if value.is_nan() {
        output.extend_bytes(&[1, 1])?;
    } else if value.is_negative_infinity() {
        output.extend_bytes(&[1, 2])?;
    } else if value.is_positive_infinity() {
        output.extend_bytes(&[1, 3])?;
    } else {
        output.extend_bytes(&[1, 0])?;
        let text = value
            .to_canonical_string_with_control(control)
            .map_err(output::resource_error)?;
        encode_bytes(text.as_bytes(), output)?;
    }
    Ok(())
}

fn encode_float_numeric(
    value: f64,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    if value.is_nan() {
        // PostgreSQL groups all NaN values together for DISTINCT.
        output.extend_bytes(&[1, 1])?;
    } else if value == f64::NEG_INFINITY {
        output.extend_bytes(&[1, 2])?;
    } else if value == f64::INFINITY {
        output.extend_bytes(&[1, 3])?;
    } else if output.legacy_numeric_reservation() {
        // Keep the predecessor's opaque lock address alongside the exact key while older and newer processes share a database. This alias is never used for equality or ordering.
        if let Some(decimal) = DecimalValue::from_f64_lossy(value) {
            encode_decimal_numeric(&decimal, output, control)?;
        } else {
            output.extend_bytes(&[1, 4])?;
            output.extend_bytes(&value.to_bits().to_be_bytes())?;
        }
    } else {
        let decimal = DecimalValue::from_f64_exact_with_control(value, control)
            .map_err(output::resource_error)?;
        encode_decimal_numeric(&decimal, output, control)?;
    }
    Ok(())
}

fn encode_temporal(value: &TemporalValue, output: &mut impl KeyOutput) -> ExecResult<()> {
    output.encoded_temporal(value);
    output.push_byte(4)?;
    let represented = if output.unix_temporal_reservation() {
        value.write_unix_reservation_key(|bytes| output.extend_bytes(bytes))?
    } else if output.legacy_temporal_reservation() {
        value.write_legacy_reservation_key(|bytes| output.extend_bytes(bytes))?
    } else {
        value.write_equality_key(|bytes| output.extend_bytes(bytes))?;
        true
    };
    if !represented {
        output.omit_reservation();
    }
    Ok(())
}

fn encode_text(
    text: &str,
    collation: Option<u32>,
    output: &mut impl KeyOutput,
    control: &ProductionControl<'_>,
) -> ExecResult<()> {
    let key = collation
        .map(|oid| {
            uqa_sql::catalog::collations::InputCollation::new(oid, output.enum_catalog())
                .equality_bytes("string hashing", text, control)
        })
        .transpose()?;
    encode_bytes(
        key.as_ref().map_or(text.as_bytes(), |key| key.as_ref()),
        output,
    )
}

fn encode_bytes(bytes: &[u8], output: &mut impl KeyOutput) -> ExecResult<()> {
    encode_len(bytes.len(), output)?;
    output.extend_bytes(bytes)?;
    Ok(())
}

fn encode_len(length: usize, output: &mut impl KeyOutput) -> ExecResult<()> {
    let length = u64::try_from(length)
        .map_err(|_| encoding_error("DISTINCT key component exceeds the binary format"))?;
    output.extend_bytes(&length.to_be_bytes())?;
    Ok(())
}

fn encoding_error(message: impl Into<String>) -> ExecError {
    ExecError::Other(message.into())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod range_tests;

#[cfg(test)]
mod declared_ranges;

#[cfg(test)]
mod temporal_tests;

#[cfg(test)]
mod production_tests;
