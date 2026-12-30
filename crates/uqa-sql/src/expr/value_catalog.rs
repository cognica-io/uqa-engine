//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed catalog identities and comparison support for SQL value consumers.

use super::enums::{EnumTypeComparisonStates, EnumTypeLabels};
use super::Result;
use std::sync::Arc;
use uqa_core::{
    memory::{Produced, ProductionControl},
    EnumValue, Value,
};

mod records;
pub use records::SQLRecordFields;
mod record_view;
pub use record_view::SQLRecordView;
mod types;
pub(crate) use types::field_type_with_control;
pub use types::type_by_oid_with_control;

pub(crate) struct ValueCompositeCatalog<'a>(pub(crate) Option<&'a dyn SQLValueCatalog>);

impl super::composites::CompositeTypeCatalog for ValueCompositeCatalog<'_> {
    fn range_descriptor(&self, oid: u32) -> Result<Option<Arc<super::RangeValueDescriptor>>> {
        self.0
            .map(|view| view.value_range_type(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn default_btree_operators(
        &self,
        ty: &crate::ColumnType,
        control: &ProductionControl<'_>,
    ) -> Result<Option<crate::catalog::index::operator_classes::DefaultBTreeOperators>> {
        self.0
            .map(|catalog| catalog.value_btree_operators(ty, control))
            .transpose()
            .map(Option::flatten)
    }

    fn array_element_type_with_control(
        &self,
        oid: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> std::result::Result<uqa_core::memory::Produced<crate::ColumnType>, crate::SQLError> {
        crate::expr::type_by_oid_with_control(oid, self.0, control)
    }

    fn composite_type_with_control(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<super::composites::OwnedCompositeTypeDescriptor>> {
        control.check()?;
        self.0
            .ok_or_else(|| {
                crate::SQLError::Internal("composite operator lookup has no catalog".into())
            })?
            .value_composite_type_with_control(oid, control)
    }

    fn composite_type(
        &self,
        oid: u32,
    ) -> Result<Option<Arc<super::composites::CompositeTypeDescriptor>>> {
        self.0
            .ok_or_else(|| {
                crate::SQLError::Internal("composite operator lookup has no catalog".into())
            })?
            .value_composite_type(oid)
    }
}

/// The comparison procedure has already been selected and its arguments evaluated.
pub fn invoke_comparison(
    engine: &dyn super::EngineHook,
    binding: &crate::ast::FunctionBinding,
    values: (&Value, &Value),
    control: &ProductionControl<'_>,
) -> Result<Option<bool>> {
    let result = invoke_value_support(engine, binding, [values.0, values.1], control)?;
    comparison_result(&result)
}

/// Evaluate the bound scalar predicate for an array element or one subquery row.
pub fn invoke_builtin_comparison(
    binding: &crate::ast::FunctionBinding,
    left: Produced<Value>,
    right: &Value,
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
) -> Result<Option<bool>> {
    let mut args = uqa_core::memory::ProductionVec::new(*control);
    for value in [left, control.copy_value(right)?] {
        let (value, memory) = value.into_parts();
        args.push_produced(control.finish((None, value), memory)?)?;
    }
    let result = super::eval_builtin_function_call_with_control(
        &binding.name,
        Some(binding),
        args.finish()?,
        control,
        context,
    )?;
    comparison_result(&result)
}

fn comparison_result(result: &Value) -> Result<Option<bool>> {
    match result {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(*b)),
        _ => Err(crate::SQLError::Internal(
            "comparison returned a non-boolean value".into(),
        )),
    }
}

pub(super) struct DeclaredComparison<'a> {
    engine: &'a dyn super::EngineHook,
    binding: Produced<crate::ast::FunctionBinding>,
}

impl<'a> DeclaredComparison<'a> {
    pub(super) fn select(
        oid: std::num::NonZeroU32,
        context: &super::EvalContext<'a>,
        collation: Option<crate::catalog::collations::CollationSelection>,
        control: &ProductionControl<'_>,
    ) -> Result<Self> {
        let engine = context
            .engine
            .ok_or_else(|| crate::SQLError::Internal("missing comparison engine".into()))?;
        let catalog = engine
            .enum_labels()
            .ok_or_else(|| crate::SQLError::Internal("missing comparison catalog".into()))?;
        let signature = catalog
            .value_operator(oid.get())
            .and_then(|row| row.implementation)
            .ok_or_else(|| {
                crate::SQLError::Internal(format!("cache lookup failed for operator {oid}"))
            })?;
        let (mut binding, memory) = catalog
            .value_support_procedure(signature.function.get(), control)?
            .into_parts();
        binding.input_collation = collation;
        Ok(Self {
            engine,
            binding: control.finish(binding, memory)?,
        })
    }

    pub(super) fn evaluate(
        &self,
        left: &Value,
        right: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<Option<bool>> {
        invoke_comparison(self.engine, &self.binding, (left, right), control)
    }
}

pub(crate) fn invoke_value_support<'a>(
    engine: &dyn super::EngineHook,
    binding: &crate::ast::FunctionBinding,
    values: impl IntoIterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let mut inputs = uqa_core::memory::ProductionVec::new(*control);
    for value in values {
        let (value, memory) = control.copy_value(value)?.into_parts();
        inputs.push_produced(control.finish((None, value), memory)?)?;
    }
    let result = invoke_support(engine, binding, inputs.finish()?, control)?;
    control.check()?;
    Ok(result)
}

/// Invoke the procedure selected during binding. A stored SQL function
/// cannot be shadowed by a same-named dynamic callback.
pub(crate) fn invoke_support(
    engine: &dyn super::EngineHook,
    binding: &crate::ast::FunctionBinding,
    inputs: Produced<Vec<(Option<String>, Value)>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if binding.builtin {
        super::eval_builtin_function_call_with_control(
            &binding.name,
            Some(binding),
            inputs,
            control,
            &super::EvalContext::new(None, &[]).with_engine(engine),
        )
    } else {
        engine
            .call_bound_user_function_with_control(binding, &inputs, control)
            .ok_or_else(|| crate::SQLError::Internal("missing bound support invocation".into()))?
    }
}

/// Type metadata and enum support used to observe already admitted SQL values. Implementations borrow one statement catalog generation and never invoke type input.
pub trait SQLValueCatalog {
    fn value_btree_operators(
        &self,
        _ty: &crate::ColumnType,
        _control: &ProductionControl<'_>,
    ) -> Result<Option<crate::catalog::index::operator_classes::DefaultBTreeOperators>> {
        Ok(None)
    }

    fn value_extension_type(
        &self,
        _value: &uqa_core::extensions::ExtensionValue,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ColumnType>> {
        Err(super::missing_type_output())
    }

    /// Validate stored bytes against the bound type's codec. Never call text input on a tuple.
    fn read_base_payload(
        &self,
        _reference: &crate::ast::BaseTypeReference,
        _bytes: &[u8],
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(super::missing_type_output())
    }

    /// Validate a binary-compatible SQL payload under the destination codec and storage identity.
    fn admit_base_payload(
        &self,
        _reference: &crate::ast::BaseTypeReference,
        _bytes: &[u8],
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        Err(super::missing_type_output())
    }

    /// Append the installed binary send result. A type's tuple representation
    /// is private to storage and need not be its wire representation.
    fn append_base_binary(
        &self,
        _reference: &crate::ast::BaseTypeReference,
        _value: &uqa_core::extensions::ExtensionValue,
        _output: &mut uqa_core::memory::ProductionVec<'_, u8>,
        _control: &ProductionControl<'_>,
    ) -> Result<()> {
        Err(super::missing_type_output())
    }

    /// Call the output procedure selected by the physical value's owning incarnation.
    fn extension_output(
        &self,
        _value: &uqa_core::extensions::ExtensionValue,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<String>> {
        Err(super::missing_type_output())
    }

    /// Retain the statement's collation declarations while an operator uses a database-local OID.
    fn value_collations(
        &self,
    ) -> Option<
        uqa_core::memory::RetainedValue<crate::catalog::collations::registry::CollationDefinitions>,
    > {
        None
    }

    fn value_operators(
        &self,
        _search: crate::catalog::operators::declared::OperatorSearch<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<crate::catalog::operators::declared::StoredOperator>>> {
        Ok(control.finish(Vec::new(), control.empty_reservation())?)
    }

    fn value_hash_support(
        &self,
        _class: u32,
        _index: &str,
    ) -> Result<crate::catalog::index::operator_classes::HashSupport> {
        Err(super::missing_type_output())
    }

    fn invoke_index_hash(
        &self,
        _binding: &crate::ast::FunctionBinding,
        _value: &Value,
        _control: &ProductionControl<'_>,
    ) -> Result<i32> {
        Err(super::missing_type_output())
    }

    fn value_btree_comparator(
        &self,
        _oid: u32,
        _control: &ProductionControl<'_>,
    ) -> Result<crate::catalog::index::operator_classes::BTreeComparator> {
        Err(crate::SQLError::Internal(
            "missing B-tree comparator".into(),
        ))
    }

    fn invoke_btree_comparator(
        &self,
        _binding: &crate::ast::FunctionBinding,
        _values: (&Value, &Value),
        _control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering> {
        Err(crate::SQLError::Internal(
            "missing B-tree invocation".into(),
        ))
    }

    fn value_row_strategies(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<(i64, i64)>>> {
        control.check()?;
        Err(crate::SQLError::Internal(format!(
            "cache lookup failed for operator {oid}"
        )))
    }

    fn value_operator(
        &self,
        _oid: u32,
    ) -> Option<crate::catalog::operators::declared::StoredOperator> {
        None
    }

    fn value_support_procedure(
        &self,
        _oid: u32,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ast::FunctionBinding>> {
        Err(super::missing_type_output())
    }

    /// Exact catalog revision of a selected routine. Built-ins have no mutable tuple.
    fn value_routine_revision(&self, _oid: u32) -> Result<Option<[u8; 16]>> {
        Ok(None)
    }

    /// The cast stored under these type identities. Generated range casts are supplied separately.
    fn value_cast(
        &self,
        _key: crate::catalog::casts::CastKey,
    ) -> Option<crate::catalog::casts::StoredCast> {
        None
    }

    fn value_has_casts(&self) -> bool {
        false
    }

    fn value_has_operators(&self) -> bool {
        false
    }

    /// Resolve the stored or generated cast procedure through its catalog identity.
    fn value_cast_binding(
        &self,
        _source: u32,
        _target: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<crate::ast::FunctionBinding>>> {
        control.check()?;
        Ok(None)
    }

    /// The selected endpoint layout of a range or multirange in this statement generation. Observation does not execute input, domain checks or a canonical support function.
    fn value_range_type(
        &self,
        _oid: u32,
    ) -> Result<Option<Arc<super::range::RangeValueDescriptor>>> {
        Ok(None)
    }

    /// Compare admitted bounds with the range's captured operator class and collation. Invocation state belongs to the support-function owner; this operation must not perform endpoint input or range canonicalization.
    fn compare_range_bounds(
        &self,
        _range_oid: u32,
        _left: &Value,
        _right: &Value,
        _control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering> {
        Err(super::SQLError::Internal(
            "selected range comparison support is unavailable".into(),
        ))
    }

    /// Return an admitted exact equality key for one finite bound under the same selected operation. Keys must coincide exactly when `compare_range_bounds` returns Equal; an ordinary hash is not an exact key. Execution owns this encoding and any selected normalization.
    fn range_bound_equality_key(
        &self,
        _range_oid: u32,
        _value: &Value,
        _control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<u8>>> {
        Err(super::SQLError::Internal(
            "selected range equality-key support is unavailable".into(),
        ))
    }

    /// The declared type for a physical OID, including domains, arrays and composites.
    fn value_type_by_oid(&self, _oid: u32) -> Result<Option<crate::ColumnType>> {
        Ok(None)
    }

    /// Native catalogs project the selected descriptor under the consumer's allowance; external adapters retain their returned metadata.
    fn value_type_by_oid_with_control(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<crate::ColumnType>>> {
        control.check()?;
        self.value_type_by_oid(oid)?
            .map(|ty| ty.retain_external_with_control(control).map_err(Into::into))
            .transpose()
    }

    /// Whether an admitted physical OID names any current catalog type, including pseudo-types without a value carrier. This lookup does not check input privileges or execute type input.
    fn value_type_exists(&self, oid: u32) -> Result<bool> {
        Ok(self.value_type_by_oid(oid)?.is_some())
    }

    /// Current SQL spelling of an admitted catalog OID alias; `None` retains numeric output.
    fn value_regtype_output(&self, _ty: &crate::ColumnType, _oid: i64) -> Result<Option<String>> {
        Ok(None)
    }

    /// The current descriptor of an admitted composite value.
    fn value_composite_type(
        &self,
        _oid: u32,
    ) -> Result<Option<Arc<super::composites::CompositeTypeDescriptor>>> {
        Ok(None)
    }

    fn value_composite_type_with_control(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<super::composites::OwnedCompositeTypeDescriptor>> {
        control.check()?;
        self.value_composite_type(oid)?
            .map(|descriptor| {
                super::composites::OwnedCompositeTypeDescriptor::from_produced(
                    descriptor.clone_with_control(control)?,
                    control,
                )
            })
            .transpose()
    }

    /// The session's comparison support functions, shared by declared type across nested array and record calls. Pure catalog readers do not own runtime state.
    fn enum_type_comparison_states(&self) -> Option<&EnumTypeComparisonStates> {
        None
    }

    /// The labels of one enum type in the statement's catalog generation, or `None` when the catalog has no such type.
    fn enum_type_labels(&self, type_oid: u32) -> Result<Option<Arc<EnumTypeLabels>>>;

    /// Resolve an already admitted physical label OID across enum types. Output uses the label's actual identity even if a retained tuple now declares another enum type; it does not repeat input safety checks.
    fn enum_value_by_oid(&self, _label_oid: u32) -> Result<Option<EnumValue>> {
        Ok(None)
    }

    /// The actual enum type and zero-based label position of an admitted physical OID in this generation. Positions have declaration/key order and avoid copying label keys for comparison.
    fn enum_label_position(&self, _label_oid: u32) -> Result<Option<(u32, usize)>> {
        Ok(None)
    }

    /// Whether the current transaction added this label to a type that it did not create. `PostgreSQL` rejects such a label until the transaction commits.
    fn enum_label_uncommitted(&self, label_oid: u32) -> bool;

    /// `format_type_be` of the type, which qualifies a type hidden by the search path.
    fn enum_type_name(&self, type_oid: u32) -> Result<Option<String>>;

    /// Whether the statement catalog defines any enum type; binding skips enum literal validation otherwise.
    fn has_enum_types(&self) -> bool;
}

/// Adapt a scalar context without requiring embedders that only provide domain or composite metadata to implement enum support.
pub struct EngineValueCatalog<'a>(pub &'a dyn super::EngineHook);

impl SQLValueCatalog for EngineValueCatalog<'_> {
    fn read_base_payload(
        &self,
        reference: &crate::ast::BaseTypeReference,
        bytes: &[u8],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .read_base_payload(reference, bytes, control)
    }

    /// Validate a binary-compatible SQL payload under the destination codec and storage identity.
    fn admit_base_payload(
        &self,
        reference: &crate::ast::BaseTypeReference,
        bytes: &[u8],
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Value>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .admit_base_payload(reference, bytes, control)
    }

    fn value_btree_operators(
        &self,
        ty: &crate::ColumnType,
        control: &ProductionControl<'_>,
    ) -> Result<Option<crate::catalog::index::operator_classes::DefaultBTreeOperators>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.value_btree_operators(ty, control))
            .transpose()
            .map(Option::flatten)
    }

    fn value_extension_type(
        &self,
        value: &uqa_core::extensions::ExtensionValue,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ColumnType>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .value_extension_type(value, control)
    }

    fn append_base_binary(
        &self,
        reference: &crate::ast::BaseTypeReference,
        value: &uqa_core::extensions::ExtensionValue,
        output: &mut uqa_core::memory::ProductionVec<'_, u8>,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .append_base_binary(reference, value, output, control)
    }

    fn extension_output(
        &self,
        value: &uqa_core::extensions::ExtensionValue,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .extension_output(value, control)
    }

    fn value_collations(
        &self,
    ) -> Option<
        uqa_core::memory::RetainedValue<crate::catalog::collations::registry::CollationDefinitions>,
    > {
        self.0.enum_labels()?.value_collations()
    }

    fn compare_range_bounds(
        &self,
        range_oid: u32,
        left: &Value,
        right: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering> {
        self.0
            .enum_labels()
            .ok_or_else(|| {
                super::SQLError::Internal("selected range comparison support is unavailable".into())
            })?
            .compare_range_bounds(range_oid, left, right, control)
    }

    fn range_bound_equality_key(
        &self,
        range_oid: u32,
        value: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<u8>>> {
        self.0
            .enum_labels()
            .ok_or_else(|| {
                super::SQLError::Internal(
                    "selected range equality-key support is unavailable".into(),
                )
            })?
            .range_bound_equality_key(range_oid, value, control)
    }

    fn value_operators(
        &self,
        search: crate::catalog::operators::declared::OperatorSearch<'_>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<crate::catalog::operators::declared::StoredOperator>>> {
        if let Some(catalog) = self.0.enum_labels() {
            return catalog.value_operators(search, control);
        }
        Ok(control.finish(Vec::new(), control.empty_reservation())?)
    }

    fn value_hash_support(
        &self,
        class: u32,
        index: &str,
    ) -> Result<crate::catalog::index::operator_classes::HashSupport> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .value_hash_support(class, index)
    }

    fn invoke_index_hash(
        &self,
        binding: &crate::ast::FunctionBinding,
        value: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<i32> {
        crate::catalog::index::operator_classes::invoke_hash(self.0, binding, value, control)
    }

    fn value_btree_comparator(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<crate::catalog::index::operator_classes::BTreeComparator> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .value_btree_comparator(oid, control)
    }

    fn invoke_btree_comparator(
        &self,
        binding: &crate::ast::FunctionBinding,
        values: (&Value, &Value),
        control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering> {
        crate::catalog::index::operator_classes::compare_procedure(self.0, binding, values, control)
    }

    fn value_row_strategies(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Vec<(i64, i64)>>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .value_row_strategies(oid, control)
    }

    fn value_operator(
        &self,
        oid: u32,
    ) -> Option<crate::catalog::operators::declared::StoredOperator> {
        self.0.enum_labels()?.value_operator(oid)
    }

    fn value_support_procedure(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<crate::ast::FunctionBinding>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .value_support_procedure(oid, control)
    }

    fn value_routine_revision(&self, oid: u32) -> Result<Option<[u8; 16]>> {
        self.0
            .enum_labels()
            .ok_or_else(super::missing_type_output)?
            .value_routine_revision(oid)
    }

    fn value_cast(
        &self,
        key: crate::catalog::casts::CastKey,
    ) -> Option<crate::catalog::casts::StoredCast> {
        self.0.enum_labels()?.value_cast(key)
    }

    fn value_has_casts(&self) -> bool {
        self.0
            .enum_labels()
            .is_some_and(|catalog| catalog.value_has_casts())
    }

    fn value_has_operators(&self) -> bool {
        self.0
            .enum_labels()
            .is_some_and(|catalog| catalog.value_has_operators())
    }

    fn value_cast_binding(
        &self,
        source: u32,
        target: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<crate::ast::FunctionBinding>>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.value_cast_binding(source, target, control))
            .transpose()
            .map(Option::flatten)
    }

    fn value_range_type(
        &self,
        oid: u32,
    ) -> Result<Option<Arc<super::range::RangeValueDescriptor>>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.value_range_type(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn value_regtype_output(&self, ty: &crate::ColumnType, oid: i64) -> Result<Option<String>> {
        self.0
            .resolve_regtype_output(ty, oid)
            .map_err(crate::SQLError::Internal)
    }

    fn value_type_by_oid(&self, oid: u32) -> Result<Option<crate::ColumnType>> {
        self.0
            .resolve_type_oid(oid)
            .map_err(crate::SQLError::Internal)
    }

    fn value_type_by_oid_with_control(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<crate::ColumnType>>> {
        self.0.resolve_type_oid_with_control(oid, control)
    }

    fn value_type_exists(&self, oid: u32) -> Result<bool> {
        self.0
            .type_oid_exists(oid)
            .map_err(crate::SQLError::Internal)
    }

    fn value_composite_type(
        &self,
        oid: u32,
    ) -> Result<Option<Arc<super::composites::CompositeTypeDescriptor>>> {
        self.0
            .composite_types()
            .map(|catalog| catalog.composite_type(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn value_composite_type_with_control(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<Option<super::composites::OwnedCompositeTypeDescriptor>> {
        control.check()?;
        self.0
            .composite_types()
            .map(|catalog| catalog.composite_type_with_control(oid, control))
            .transpose()
            .map(Option::flatten)
    }

    fn enum_type_comparison_states(&self) -> Option<&EnumTypeComparisonStates> {
        self.0.enum_labels()?.enum_type_comparison_states()
    }

    fn enum_type_labels(&self, oid: u32) -> Result<Option<Arc<EnumTypeLabels>>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.enum_type_labels(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn enum_value_by_oid(&self, oid: u32) -> Result<Option<EnumValue>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.enum_value_by_oid(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn enum_label_position(&self, oid: u32) -> Result<Option<(u32, usize)>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.enum_label_position(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn enum_label_uncommitted(&self, oid: u32) -> bool {
        self.0
            .enum_labels()
            .is_some_and(|catalog| catalog.enum_label_uncommitted(oid))
    }

    fn enum_type_name(&self, oid: u32) -> Result<Option<String>> {
        self.0
            .enum_labels()
            .map(|catalog| catalog.enum_type_name(oid))
            .transpose()
            .map(Option::flatten)
    }

    fn has_enum_types(&self) -> bool {
        self.0
            .enum_labels()
            .is_some_and(SQLValueCatalog::has_enum_types)
    }
}
