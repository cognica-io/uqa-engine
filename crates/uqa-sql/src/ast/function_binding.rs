//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

use super::{ColumnType, EnumFunctionOperation, RangeSubtype};

mod input;
mod legacy;
mod ownership;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FunctionBinding {
    /// Stable identity of a bound user routine. Built-ins and unbound calls leave this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_id: Option<[u8; 16]>,
    /// `pg_proc` identity selected for a catalog built-in. Parser-only operations have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_oid: Option<std::num::NonZeroU32>,
    /// Bound names are replaced as a whole when a routine is renamed.
    pub name: Box<str>,
    pub argument_types: Vec<String>,
    #[serde(default)]
    pub builtin: bool,
    /// Executor operation selected structurally during parsing or overload binding. SQL-visible routine lookup never consults display-name conventions for these operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<FunctionDispatch>,
    /// Concrete invocation contract selected during routine overload resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<Box<RoutineInvocationBinding>>,
    /// Type information for field selection, assignment, or output conversion in the selected operation.
    #[serde(flatten)]
    pub value_binding: Option<Box<FunctionValueBinding>>,
    /// A typed overload-resolution failure retained until the expression reaches a fallible planning or execution boundary. This never reuses the SQL function-name namespace as an error channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_error: Option<Box<FunctionResolutionError>>,
    /// The collation analysis selected for the call's collatable inputs, `PostgreSQL`'s `inputcollid`: the merged collation of its arguments, where an explicit `COLLATE` wins and conflicting implicit collations leave zero, an indeterminate selection that a collation-dependent function reports when it runs. A call without collatable inputs records nothing. Definitions stored before this selection was retained also record nothing; [`Self::selected_input_collation`] then supplies the database default collation, which is what `PostgreSQL` records when every collatable input carries the default collation, and recreating such a definition records its actual selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_collation: Option<crate::catalog::collations::CollationSelection>,
}

impl<'de> Deserialize<'de> for FunctionBinding {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        input::StoredBinding::deserialize(deserializer)?
            .with_stored_dispatch(&uqa_core::memory::ProductionControl::uncontrolled())
            .map_err(serde::de::Error::custom)
    }
}

/// The built-in Boolean operator and concrete input type OIDs selected for a scalar-array comparison.
/// The right type denotes one element even for a multidimensional array.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrayOperator {
    pub oid: std::num::NonZeroU32,
    pub left: u32,
    pub right: u32,
}

/// Typed native value operations share one optional allocation. The external keys preserve stored field-selection bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionValueBinding {
    CompositeField(CompositeFieldBinding),
    Assignment(super::AssignmentBinding),
    /// Argument type OIDs for type output functions and operators with a polymorphic result.
    OutputTypes(Vec<u32>),
    /// The operator owns the expression dependency even when another operator uses the same procedure.
    Operator(std::num::NonZeroU32),
    ArrayOperator(ArrayOperator),
    /// Parser operation retained until the operand types select a particular operator.
    OperatorSyntax(crate::catalog::operators::ScalarOperator),
    /// SQL value syntax is independent of the session's routine namespace.
    #[serde(rename = "sql_value")]
    SQLValue(super::SQLValueExpression),
    /// Explicit namespace for operator syntax with a native dispatch.
    OperatorNamespace(std::num::NonZeroU32),
    ModelScan(crate::catalog::extensions::ModelScanBinding),
    /// Named tuple descriptor of an array element or a JSON base row.
    /// A typed NULL retains the same descriptor as a populated value.
    CompositeElement(std::num::NonZeroU32),
}

impl FunctionBinding {
    /// A selected JSON path call has a document and one path array once its variadic invocation has been consumed.
    #[must_use]
    pub fn has_packed_json_path(&self) -> bool {
        matches!(
            self.dispatch,
            Some(FunctionDispatch::JSONExtractPath { .. })
        ) && self.invocation.is_none()
    }

    pub(crate) fn bootstrap_operator_namespace() -> std::num::NonZeroU32 {
        let oid = crate::catalog::oids::schema_oid(crate::catalog::PG_CATALOG_SCHEMA);
        u32::try_from(oid)
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .expect("bootstrap namespace OID")
    }

    pub fn is_qualified_builtin_operator(&self) -> bool {
        matches!(self.value_binding.as_deref(), Some(FunctionValueBinding::OperatorNamespace(oid)) if *oid == Self::bootstrap_operator_namespace())
    }

    /// Validation consumes a named row but returns a scalar boolean.
    pub fn composite_element_oid(&self) -> Option<u32> {
        self.composite_input_oid()
            .filter(|_| self.scalar_source_entry().is_none())
    }

    pub(crate) fn composite_input_oid(&self) -> Option<u32> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::CompositeElement(oid)) if self.builtin => Some(oid.get()),
            _ => None,
        }
    }

    pub fn model_scan(&self) -> Option<crate::catalog::extensions::BoundModelScan> {
        self.model_binding().map(|scan| scan.target)
    }

    pub fn model_binding(&self) -> Option<&crate::catalog::extensions::ModelScanBinding> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::ModelScan(scan)) if self.builtin => Some(scan),
            _ => None,
        }
    }

    /// A keyword and an ordinary invocation can share a procedure. Preserve the
    /// parser's choice whenever overload selection rebuilds that same binding.
    pub(crate) fn selected_keyword(
        previous: Option<&Self>,
        oid: Option<std::num::NonZeroU32>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        uqa_core::memory::Produced<Option<Box<FunctionValueBinding>>>,
        uqa_core::ValueRetentionError,
    > {
        let Some(value) = previous
            .filter(|b| oid.is_some() && b.builtin_oid == oid)
            .and_then(Self::sql_value)
        else {
            return control.finish(None, control.empty_reservation());
        };
        let memory = control.reserve(size_of::<FunctionValueBinding>())?;
        control.finish(
            Some(Box::new(FunctionValueBinding::SQLValue(value))),
            memory,
        )
    }

    pub(crate) fn sql_value(&self) -> Option<super::SQLValueExpression> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::SQLValue(value)) => Some(*value),
            _ => None,
        }
    }

    /// Catalog syntax and overloaded match syntax need operand selection even with no local operator declarations.
    pub(crate) fn needs_operator_selection(&self) -> bool {
        self.dispatch == Some(FunctionDispatch::CatalogBinary)
            || self.scalar_operator().is_some_and(|op| {
                op.uses_catalog_procedure()
                    || op == crate::catalog::operators::ScalarOperator::Match
            })
    }

    pub fn scalar_operator(&self) -> Option<crate::catalog::operators::ScalarOperator> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::OperatorSyntax(op)) => Some(*op),
            _ => None,
        }
    }

    /// The comparison already has its definition-time operator identity.
    pub(crate) fn has_selected_operator(&self) -> bool {
        self.operator_oid().is_some() || self.array_operator().is_some()
    }

    pub fn array_operator(&self) -> Option<ArrayOperator> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::ArrayOperator(selected)) => Some(*selected),
            _ => None,
        }
    }

    pub fn operator_oid(&self) -> Option<std::num::NonZeroU32> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::Operator(oid)) => Some(*oid),
            _ => None,
        }
    }

    pub fn output_types(&self) -> Option<&[u32]> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::OutputTypes(types)) => Some(types),
            _ => None,
        }
    }
    /// An explicit variadic array records its element type once. Expanded
    /// arguments retain that type at every position following the fixed inputs.
    pub(crate) fn expanded_output_type(&self, index: usize) -> Option<u32> {
        let position = match self.invocation.as_deref().map(|call| call.variadic_mode) {
            Some(RoutineVariadicMode::Explicit { parameter_index }) => index.min(parameter_index),
            _ => index,
        };
        self.output_types()?.get(position).copied()
    }

    pub fn composite_field(&self) -> Option<&CompositeFieldBinding> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::CompositeField(field)) => Some(field),
            _ => None,
        }
    }
    pub fn composite_field_mut(&mut self) -> Option<&mut CompositeFieldBinding> {
        match self.value_binding.as_deref_mut() {
            Some(FunctionValueBinding::CompositeField(field)) => Some(field),
            _ => None,
        }
    }
    pub fn set_composite_field(&mut self, field: CompositeFieldBinding) {
        self.value_binding = Some(Box::new(FunctionValueBinding::CompositeField(field)));
    }
    pub fn assignment(&self) -> Option<&super::AssignmentBinding> {
        match self.value_binding.as_deref() {
            Some(FunctionValueBinding::Assignment(assignment)) => Some(assignment),
            _ => None,
        }
    }
    pub fn set_assignment(&mut self, assignment: super::AssignmentBinding) {
        self.value_binding = Some(Box::new(FunctionValueBinding::Assignment(assignment)));
    }
}

/// A field selected during preparation. Attribute numbers are never reused, even when a later attribute has the same name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositeFieldBinding {
    pub type_oid: u32,
    pub number: i16,
    pub result_type: super::ColumnType,
    /// The field's declaration at preparation, independently of the argument's collation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collation_oid: Option<u32>,
    pub dropped: bool,
    /// The live attribute type in an executable copy, when it differs from the original type OID. Type modifiers do not change `FieldSelect`'s result contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_type: Option<super::ColumnType>,
}

impl CompositeFieldBinding {
    /// A record descriptor belongs to the expression that produced it.
    /// Its fields have positions but no named composite catalog entry.
    pub(crate) fn is_record_field(&self) -> bool {
        i64::from(self.type_oid)
            == crate::catalog::type_metadata::pg_type_oid(&super::ColumnType::Record)
    }
}

/// Static function-call failure discovered while binding declared argument types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FunctionResolutionError {
    UndefinedFunction { signature: String },
    Operator(Box<OperatorResolutionError>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperatorResolutionError {
    pub sqlstate: String,
    pub message: String,
}

impl FunctionResolutionError {
    #[must_use]
    pub fn sql_error(&self) -> crate::SQLError {
        match self {
            Self::UndefinedFunction { signature } => {
                crate::SQLError::undefined_function_call(signature)
            }
            Self::Operator(error) => crate::SQLError::Routine {
                sqlstate: error.sqlstate.clone(),
                message: error.message.clone(),
            },
        }
    }
}

/// SQL conditional expressions represented by dedicated `PostgreSQL` parser nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConditionalExpression {
    Coalesce,
    Greatest,
    Least,
    NullIf,
}

impl ConditionalExpression {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Coalesce => "coalesce",
            Self::Greatest => "greatest",
            Self::Least => "least",
            Self::NullIf => "nullif",
        }
    }

    pub(crate) const fn accepts_arity(self, count: usize) -> bool {
        match self {
            Self::NullIf => count == 2,
            Self::Coalesce | Self::Greatest | Self::Least => count > 0,
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::Coalesce, Self::Greatest, Self::Least, Self::NullIf]
            .into_iter()
            .find(|kind| name.eq_ignore_ascii_case(kind.name()))
    }

    fn from_parser_name(name: &str) -> Option<Self> {
        Self::from_name(name).filter(|kind| kind.name() == name)
    }

    /// An unbound scalar input may still need lookup; a bound routine already has an identity.
    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        match binding {
            Some(binding) => binding.conditional_expression(),
            None => Self::from_name(name),
        }
    }
}

/// Structural identity for parser-owned expressions and overload-specific built-in implementations. These variants occupy no SQL function-name namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FunctionDispatch {
    NumericOperator(NumericOperator),
    /// The selected set-returning lock observation procedure.
    #[serde(rename = "LockObservation")]
    CatalogRecord(crate::catalog::record_function::CatalogRecord),
    ModelReport(crate::catalog::extensions::ModelReport),
    Backend(crate::catalog::builtin_routines::BackendFunction),
    /// The build subphase declared by an index access method.
    IndexBuildPhaseName,
    OperatorProcedure(std::num::NonZeroU32),
    /// Read the selected object's ACL in the statement's catalog snapshot.
    ObjectPrivilege(crate::catalog::security::privilege_inquiries::ObjectPrivilegeFunction),
    /// SQL pattern syntax, retaining its selected binary operator after escape processing.
    Pattern {
        operator: super::PatternOperator,
        oid: Option<std::num::NonZeroU32>,
    },
    /// A parser-owned escape helper, evaluated and folded independently of the strict match operator.
    PatternEscape {
        similar: bool,
    },
    /// A non-strict SQL Boolean test, distinct from routine lookup and equality.
    BooleanTest(BooleanTest),
    /// A collation clause, retaining its selected identity independently of its written name.
    Collate {
        oid: Option<u32>,
    },
    /// The selected argument metadata of `pg_collation_for`; the argument still executes before the observation.
    CollationFor {
        collation_oid: u32,
        noncollatable_type_oid: Option<u32>,
    },
    /// The analyzed argument type of `pg_typeof`; ordinary argument evaluation still precedes the observation.
    TypeOf {
        type_oid: u32,
    },
    /// A catalog-selected text routine that reads its operands through their declared output functions.
    TextOutput(crate::catalog::builtin_routines::TextOutputFunction),
    NamedArgument,
    VariadicArgument,
    ArraySubscripts,
    ArraySlices,
    /// Slice syntax with independently retained omitted endpoints.
    ArraySlicesWithBounds(super::ArraySliceBounds),
    Subscript,
    Slice,
    /// `(expression).field`: the field of a composite value, or the key of a document map.
    FieldSelect,
    /// Rebuild a typed assignment path using the binding's operand positions.
    AssignmentStore,
    AnyOperator,
    AllOperator,
    IsDistinct,
    /// Negation synthesized by IS NOT DISTINCT FROM, whose operand is not a written Boolean context.
    DistinctNot,
    /// Disjunction of selected ROW DISTINCT field comparisons, with ordered short-circuit evaluation.
    RowDistinct,
    /// One selected DISTINCT comparison of complete field values; nested ROW constructors remain one record-valued operand.
    ValueIsDistinct,
    /// XMLPARSE fixes its document mode and whitespace option in the grammar.
    XMLParse {
        document: bool,
        preserve_whitespace: bool,
    },
    /// The outer NULL test selected by DISTINCT against a bare NULL, without testing individual record fields or requiring equality.
    ValueNullTest {
        negated: bool,
    },
    BetweenSymmetric,
    ToBinInt4,
    ToBinInt8,
    ToHexInt4,
    ToHexInt8,
    ToOctInt4,
    ToOctInt8,
    RandomInt4Range,
    RandomInt8Range,
    RandomNumericRange,
    /// `substring(text, text)`: the POSIX regular-expression extraction selected by overload resolution, never inferred from argument values.
    RegexSubstring,
    /// `substring(text, text, text)`: SQL regular-expression extraction, which applies `similar_to_escape` before the POSIX extraction.
    SimilarSubstring,
    #[serde(rename = "ArraySortJson")]
    ArraySortJSON,
    /// SQL concatenation syntax, with its selected catalog overload after operand analysis.
    Concat {
        oid: Option<u32>,
    },
    /// The selected array `||` overload, retained even when its arguments evaluate to NULL.
    ArrayConcat,
    ArrayAppend,
    ArrayPrepend,
    /// A resolved JSON path function whose final argument is the declared text array.
    #[serde(rename = "JsonPath")]
    JSONExtractPath {
        as_text: bool,
        jsonb: bool,
    },
    #[serde(rename = "JsonExtract")]
    JSONExtract {
        as_text: bool,
        path: bool,
    },
    Range {
        operation: RangeFunctionOperation,
        subtype: RangeSubtype,
        multirange: bool,
    },
    /// A range operation bound to the selected catalog range or multirange input.
    DeclaredRange {
        operation: RangeFunctionOperation,
        type_oid: u32,
    },
    /// An `anyenum` support function bound to one concrete enum type.
    Enum {
        operation: EnumFunctionOperation,
        type_oid: u32,
    },
    /// The current MERGE action, read from the executor-owned row attribute.
    MergeAction,
    Conditional(ConditionalExpression),
    /// The input, output, wire encoding or comparison selected by the type's catalog signature.
    TypeSupport {
        operation: TypeSupportOperation,
        type_oid: u32,
    },
    /// A binary operator awaiting its operand types. Its token is in the call's name until the catalog selects the typed implementation.
    CatalogBinary,
    /// The input and output type identities of a selected binary or I/O coercion.
    BinaryCast(crate::catalog::casts::CastKey),
    InputOutputCast(crate::catalog::casts::CastKey),
}

/// Operations provided by built-in scalar types to ordinary SQL callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeSupportOperation {
    Input,
    Output,
    Send,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Compare,
    Smaller,
    Larger,
    Hash,
    ExtendedHash,
    FromNumeric,
    AddOffset,
    SubtractOffset,
    Difference,
}

impl TypeSupportOperation {
    pub(crate) const fn predicate(self) -> Option<super::ComparisonOperator> {
        use super::ComparisonOperator as C;
        match self {
            Self::Equal => Some(C::Equal),
            Self::NotEqual => Some(C::NotEqual),
            Self::Less => Some(C::Less),
            Self::LessEqual => Some(C::LessEqual),
            Self::Greater => Some(C::Greater),
            Self::GreaterEqual => Some(C::GreaterEqual),
            _ => None,
        }
    }

    /// Return the SQL result type of the operation bound to this catalog type.
    pub(crate) fn result_type(
        self,
        type_oid: u32,
    ) -> Result<&'static super::ColumnType, crate::SQLError> {
        use crate::catalog::{operators::OperandType, type_metadata::builtin_scalar_type};
        let result_oid = match self {
            Self::Input
            | Self::Smaller
            | Self::Larger
            | Self::FromNumeric
            | Self::AddOffset
            | Self::SubtractOffset => type_oid,
            Self::Difference => OperandType::Numeric as u32,
            Self::Output => super::ExpressionPseudoType::CString as u32,
            Self::Send => OperandType::Bytea as u32,
            Self::Equal
            | Self::NotEqual
            | Self::Less
            | Self::LessEqual
            | Self::Greater
            | Self::GreaterEqual => OperandType::Bool as u32,
            Self::Compare | Self::Hash => OperandType::Int4 as u32,
            Self::ExtendedHash => OperandType::Int8 as u32,
        };
        builtin_scalar_type(result_oid).ok_or_else(|| {
            crate::SQLError::Internal(format!("unknown type support OID {result_oid}"))
        })
    }
}

/// The six predicates over SQL's true, false and NULL Boolean inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BooleanTest {
    IsTrue,
    IsNotTrue,
    IsFalse,
    IsNotFalse,
    IsUnknown,
    IsNotUnknown,
}

impl BooleanTest {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::IsTrue => "IS TRUE",
            Self::IsNotTrue => "IS NOT TRUE",
            Self::IsFalse => "IS FALSE",
            Self::IsNotFalse => "IS NOT FALSE",
            Self::IsUnknown => "IS UNKNOWN",
            Self::IsNotUnknown => "IS NOT UNKNOWN",
        }
    }

    /// Stable `PostgreSQL` catalog node identity, independent of parser protobuf tags.
    #[must_use]
    pub const fn catalog_code(self) -> i64 {
        match self {
            Self::IsTrue => 0,
            Self::IsNotTrue => 1,
            Self::IsFalse => 2,
            Self::IsNotFalse => 3,
            Self::IsUnknown => 4,
            Self::IsNotUnknown => 5,
        }
    }

    #[must_use]
    pub const fn from_catalog_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::IsTrue),
            1 => Some(Self::IsNotTrue),
            2 => Some(Self::IsFalse),
            3 => Some(Self::IsNotFalse),
            4 => Some(Self::IsUnknown),
            5 => Some(Self::IsNotUnknown),
            _ => None,
        }
    }
}

/// Operation selected for one typed range or multirange call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RangeFunctionOperation {
    Lower,
    Upper,
    IsEmpty,
    LowerInclusive,
    UpperInclusive,
    LowerInfinite,
    UpperInfinite,
    Merge,
    Multirange,
    Overlap,
    Contains,
    ContainedBy,
    /// The range operand is first; the second operand has its declared subtype.
    ContainsElement,
    /// The range operand is second; the first operand has its declared subtype.
    ElementContainedBy,
    Adjacent,
    StrictlyLeft,
    StrictlyRight,
    DoesNotExtendRight,
    DoesNotExtendLeft,
}

impl From<crate::catalog::casts::CastOperation> for FunctionDispatch {
    fn from(operation: crate::catalog::casts::CastOperation) -> Self {
        use crate::catalog::casts::CastOperation;
        match operation {
            CastOperation::Binary(key) => Self::BinaryCast(key),
            CastOperation::InputOutput(key) => Self::InputOutputCast(key),
        }
    }
}

impl FunctionDispatch {
    /// Collation and array indirection preserve the target name of the operand.
    pub(crate) fn inherits_operand_name(self) -> bool {
        matches!(
            self,
            Self::Collate { .. }
                | Self::ArraySubscripts
                | Self::ArraySlices
                | Self::ArraySlicesWithBounds(_)
                | Self::Subscript
                | Self::Slice
        )
    }

    /// Comparison syntax that retains the selected operator alongside the outer operation.
    pub(crate) fn comparison_operands(self) -> bool {
        matches!(
            self,
            Self::AnyOperator
                | Self::AllOperator
                | Self::IsDistinct
                | Self::ValueIsDistinct
                | Self::Conditional(ConditionalExpression::NullIf)
        )
    }

    pub const fn cast_operation(self) -> Option<crate::catalog::casts::CastOperation> {
        use crate::catalog::casts::CastOperation;
        match self {
            Self::BinaryCast(key) => Some(CastOperation::Binary(key)),
            Self::InputOutputCast(key) => Some(CastOperation::InputOutput(key)),
            _ => None,
        }
    }

    /// Operations with exactly one catalog procedure, including stored calls without explicit OIDs.
    pub(crate) fn fixed_procedure_oid(self) -> Option<std::num::NonZeroU32> {
        match self {
            Self::CatalogRecord(operation) => Some(operation.identity().nonzero_oid()),
            Self::Backend(operation) => Some(operation.entry().identity().nonzero_oid()),
            Self::OperatorProcedure(oid) => Some(oid),
            Self::IndexBuildPhaseName => Some(
                crate::catalog::access_methods::INDEX_BUILD_PHASE_NAME
                    .identity()
                    .nonzero_oid(),
            ),
            _ => None,
        }
    }

    /// These older call records can retain a procedure signature alongside the selected implementation. Operator and parser nodes have separate identities.
    fn retains_procedure_signature(self) -> bool {
        matches!(
            self,
            Self::ObjectPrivilege(_)
                | Self::CollationFor { .. }
                | Self::TypeOf { .. }
                | Self::TextOutput(_)
                | Self::ToBinInt4
                | Self::ToBinInt8
                | Self::ToHexInt4
                | Self::ToHexInt8
                | Self::ToOctInt4
                | Self::ToOctInt8
                | Self::RandomInt4Range
                | Self::RandomInt8Range
                | Self::RandomNumericRange
                | Self::RegexSubstring
                | Self::SimilarSubstring
                | Self::ArraySortJSON
                | Self::JSONExtractPath { .. }
                | Self::Range { .. }
                | Self::DeclaredRange { .. }
                | Self::Enum { .. }
                | Self::TypeSupport { .. }
        )
    }

    /// Grammar constructs whose operands use assignment coercion to a fixed type.
    pub(crate) const fn assignment_inputs(self) -> Option<&'static [ColumnType]> {
        match self {
            Self::XMLParse { .. } => Some(const { &[ColumnType::Text] }),
            _ => None,
        }
    }

    /// Whether this expression retains SQL concatenation syntax and operand roles.
    #[must_use]
    pub const fn is_concatenation(self) -> bool {
        matches!(
            self,
            Self::Concat { .. } | Self::ArrayConcat | Self::ArrayAppend | Self::ArrayPrepend
        )
    }

    /// Human-readable expression label used only in diagnostics and serialized plans; dispatch is always selected by the enum variant.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MergeAction => "merge_action",
            Self::Conditional(kind) => kind.name(),
            Self::NumericOperator(operator) => operator.symbol(),
            Self::OperatorProcedure(_) => "operator procedure",
            Self::CatalogBinary => "binary operator",
            Self::BinaryCast(_) | Self::InputOutputCast(_) => "CAST",
            Self::TypeSupport { .. } => "type support function",
            Self::Pattern { operator, .. } => operator.syntax(),
            Self::PatternEscape { similar: false } => "pg_catalog.like_escape",
            Self::PatternEscape { similar: true } => "pg_catalog.similar_to_escape",
            Self::BooleanTest(test) => test.label(),
            Self::Collate { .. } => "COLLATE",
            Self::CollationFor { .. } => "pg_catalog.pg_collation_for",
            Self::TypeOf { .. } => "pg_catalog.pg_typeof",
            Self::TextOutput(operation) => operation.name(),
            Self::IndexBuildPhaseName => {
                crate::catalog::access_methods::INDEX_BUILD_PHASE_NAME.name
            }
            Self::NamedArgument => "named argument",
            Self::VariadicArgument => "VARIADIC argument",
            Self::ArraySubscripts | Self::Subscript => "subscript",
            Self::ArraySlices | Self::ArraySlicesWithBounds(_) | Self::Slice => "slice",
            Self::FieldSelect => "field selection",
            Self::AssignmentStore => "assignment",
            Self::AnyOperator => "ANY operator",
            Self::AllOperator => "ALL operator",
            Self::IsDistinct | Self::ValueIsDistinct | Self::RowDistinct => "IS DISTINCT FROM",
            Self::DistinctNot => "IS NOT DISTINCT FROM",
            Self::XMLParse { .. } => "xmlparse",
            Self::ValueNullTest { negated: false } => "IS NULL",
            Self::ValueNullTest { negated: true } => "IS NOT NULL",
            Self::ObjectPrivilege(function) => function.name(),
            Self::CatalogRecord(observation) => observation.identity().name,
            Self::ModelReport(report) => report.name(),
            Self::Backend(function) => function.entry().name,
            Self::BetweenSymmetric => "BETWEEN SYMMETRIC",
            Self::ToBinInt4 | Self::ToBinInt8 => "pg_catalog.to_bin",
            Self::ToHexInt4 | Self::ToHexInt8 => "pg_catalog.to_hex",
            Self::ToOctInt4 | Self::ToOctInt8 => "pg_catalog.to_oct",
            Self::RandomInt4Range | Self::RandomInt8Range | Self::RandomNumericRange => {
                "pg_catalog.random"
            }
            Self::RegexSubstring | Self::SimilarSubstring => "pg_catalog.substring",
            Self::ArraySortJSON => "pg_catalog.array_sort",
            Self::Concat { .. } => "||",
            Self::ArrayConcat => "pg_catalog.array_cat",
            Self::ArrayAppend => "pg_catalog.array_append",
            Self::ArrayPrepend => "pg_catalog.array_prepend",
            Self::JSONExtractPath {
                as_text: false,
                jsonb: false,
            } => "pg_catalog.json_extract_path",
            Self::JSONExtractPath {
                as_text: true,
                jsonb: false,
            } => "pg_catalog.json_extract_path_text",
            Self::JSONExtractPath {
                as_text: false,
                jsonb: true,
            } => "pg_catalog.jsonb_extract_path",
            Self::JSONExtractPath {
                as_text: true,
                jsonb: true,
            } => "pg_catalog.jsonb_extract_path_text",
            Self::JSONExtract { as_text: false, .. } => "JSON extraction operator",
            Self::JSONExtract { as_text: true, .. } => "JSON text extraction operator",
            Self::Range { operation, .. } | Self::DeclaredRange { operation, .. } => {
                operation.label()
            }
            Self::Enum { operation, .. } => operation.label(),
        }
    }

    #[must_use]
    pub const fn is_call_argument_marker(self) -> bool {
        matches!(self, Self::NamedArgument | Self::VariadicArgument)
    }

    pub(crate) fn infix_symbol(self) -> Option<&'static str> {
        match self {
            Self::Pattern { operator, .. } => Some(operator.symbol()),
            Self::Range { operation, .. } | Self::DeclaredRange { operation, .. } => {
                operation.operator_symbol()
            }
            _ => self.json_extraction_symbol(),
        }
    }

    /// The SQL spelling of a retained JSON extraction operator, independent of its diagnostic label.
    #[must_use]
    pub const fn json_extraction_symbol(self) -> Option<&'static str> {
        match self {
            Self::JSONExtract {
                as_text: false,
                path: false,
            } => Some("->"),
            Self::JSONExtract {
                as_text: true,
                path: false,
            } => Some("->>"),
            Self::JSONExtract {
                as_text: false,
                path: true,
            } => Some("#>"),
            Self::JSONExtract {
                as_text: true,
                path: true,
            } => Some("#>>"),
            _ => None,
        }
    }
}

/// Numeric operator syntax, kept separate from ordinary calls such as `mod` or `abs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NumericOperator {
    Modulo,
    Power,
    Plus,
    SquareRoot,
    CubeRoot,
    Absolute,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    ShiftLeft,
    ShiftRight,
}

impl NumericOperator {
    #[must_use]
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Modulo => "%",
            Self::Power => "^",
            Self::Plus => "+",
            Self::SquareRoot => "|/",
            Self::CubeRoot => "||/",
            Self::Absolute => "@",
            Self::BitAnd => "&",
            Self::BitOr => "|",
            Self::BitXor => "#",
            Self::BitNot => "~",
            Self::ShiftLeft => "<<",
            Self::ShiftRight => ">>",
        }
    }

    #[must_use]
    pub const fn arity(self) -> usize {
        match self {
            Self::Modulo
            | Self::Power
            | Self::BitAnd
            | Self::BitOr
            | Self::BitXor
            | Self::ShiftLeft
            | Self::ShiftRight => 2,
            Self::Plus | Self::SquareRoot | Self::CubeRoot | Self::Absolute | Self::BitNot => 1,
        }
    }
}

impl RangeFunctionOperation {
    pub(crate) const fn is_accessor(self) -> bool {
        matches!(
            self,
            Self::Lower
                | Self::Upper
                | Self::IsEmpty
                | Self::LowerInclusive
                | Self::UpperInclusive
                | Self::LowerInfinite
                | Self::UpperInfinite
        )
    }

    pub(crate) fn accepts_input(self, ty: &ColumnType, count: usize) -> bool {
        let multi = matches!(
            crate::type_resolution::base_type(ty),
            ColumnType::Multirange(_) | ColumnType::DeclaredMultirange(_)
        );
        match self {
            Self::Merge => count == if multi { 1 } else { 2 },
            Self::Multirange => !multi && count == 1,
            _ if self.is_accessor() => count == 1,
            _ => count == 2,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lower => "pg_catalog.lower",
            Self::Upper => "pg_catalog.upper",
            Self::IsEmpty => "pg_catalog.isempty",
            Self::LowerInclusive => "pg_catalog.lower_inc",
            Self::UpperInclusive => "pg_catalog.upper_inc",
            Self::LowerInfinite => "pg_catalog.lower_inf",
            Self::UpperInfinite => "pg_catalog.upper_inf",
            Self::Merge => "pg_catalog.range_merge",
            Self::Multirange => "pg_catalog.multirange",
            Self::Overlap => "range overlap operator",
            Self::Contains => "range contains operator",
            Self::ContainedBy => "range contained-by operator",
            Self::ContainsElement => "range contains element operator",
            Self::ElementContainedBy => "element contained-by range operator",
            Self::Adjacent => "range adjacent operator",
            Self::StrictlyLeft => "range strictly left operator",
            Self::StrictlyRight => "range strictly right operator",
            Self::DoesNotExtendRight => "range does not extend right operator",
            Self::DoesNotExtendLeft => "range does not extend left operator",
        }
    }
}

/// Concrete parameter and result types selected for one routine invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineInvocationBinding {
    /// Zero-based declared parameter index for each call argument, aligned with the call argument list.
    pub argument_positions: Vec<usize>,
    /// Concrete coercion target for each call argument, aligned with the call argument list.
    pub argument_targets: Vec<String>,
    /// Declared source types before argument coercion; absent only in legacy bindings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argument_sources: Vec<Option<String>>,
    /// Concrete type for each declared parameter, aligned with [`crate::ast::CreateFunction::params`].
    pub parameter_types: Vec<String>,
    /// Concrete invocation result type after polymorphic substitution.
    pub return_type: Option<String>,
    /// Whether and where the declared variadic parameter participates in this invocation.
    pub variadic_mode: RoutineVariadicMode,
}

/// Call syntax selected for a routine's variadic parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RoutineVariadicMode {
    /// The invocation does not use a variadic parameter.
    #[default]
    None,
    /// Trailing call arguments are expanded into the declared variadic array parameter.
    Expanded {
        /// Zero-based index in [`crate::ast::CreateFunction::params`].
        parameter_index: usize,
    },
    /// An explicit `VARIADIC` array argument supplies the declared variadic parameter.
    Explicit {
        /// Zero-based index in [`crate::ast::CreateFunction::params`].
        parameter_index: usize,
    },
}

impl FunctionBinding {
    /// Preserve the predecessor format's encoded omission before an optimizer can fold supplied expressions to NULL.
    #[doc(hidden)]
    pub fn upgrade_legacy_array_slices(
        binding: &mut Option<Self>,
        arguments: usize,
        is_bare_null: impl Fn(usize) -> bool,
    ) -> bool {
        let Some(bounds) =
            Self::legacy_array_slice_bounds(binding.as_ref(), arguments, is_bare_null)
        else {
            return false;
        };
        let binding = binding.as_mut().expect("selected legacy slice binding");
        binding.dispatch = Some(FunctionDispatch::ArraySlicesWithBounds(bounds));
        true
    }

    pub(crate) fn legacy_array_slice_bounds(
        binding: Option<&Self>,
        arguments: usize,
        is_bare_null: impl Fn(usize) -> bool,
    ) -> Option<super::ArraySliceBounds> {
        binding.filter(|binding| binding.dispatch == Some(FunctionDispatch::ArraySlices))?;
        super::ArrayAccess::legacy_slice_bounds(arguments, is_bare_null)
    }

    /// Construct the identity marker used when `PostgreSQL` parses a polymorphic syntax expression instead of an ordinary function call.
    #[must_use]
    pub fn polymorphic_builtin_syntax(name: &str) -> Self {
        let kind = ConditionalExpression::from_parser_name(name).expect("conditional syntax name");
        Self::dispatched(FunctionDispatch::Conditional(kind))
    }

    /// Construct a parser- or binder-owned expression with an identity that cannot collide with a SQL routine name.
    #[must_use]
    pub fn dispatched(dispatch: FunctionDispatch) -> Self {
        Self::dispatched_with_control(
            dispatch,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .expect("ordinary dispatch constructor cannot be cancelled or limited")
        .into_uncontrolled()
        .expect("ordinary dispatch owner")
    }

    pub fn dispatched_with_control(
        dispatch: FunctionDispatch,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, uqa_core::ValueRetentionError> {
        let (name, memory) = control
            .copy_text(dispatch.label())?
            .into_boxed_str(control)?
            .into_parts();
        control.finish(
            Self {
                object_id: None,
                builtin_oid: dispatch.fixed_procedure_oid(),
                name,
                argument_types: Vec::new(),
                builtin: true,
                dispatch: Some(dispatch),
                invocation: None,
                value_binding: None,
                resolution_error: None,
                input_collation: None,
            },
            memory,
        )
    }

    /// Preserve an undefined-overload error structurally without fabricating a dispatch name.
    #[must_use]
    pub fn undefined_function(name: impl Into<String>, signature: impl Into<String>) -> Self {
        Self {
            object_id: None,
            builtin_oid: None,
            name: name.into().into_boxed_str(),
            argument_types: Vec::new(),
            builtin: false,
            dispatch: None,
            invocation: None,
            value_binding: None,
            resolution_error: Some(Box::new(FunctionResolutionError::UndefinedFunction {
                signature: signature.into(),
            })),
            input_collation: None,
        }
    }

    /// Upgrade one function node from older serialized catalog syntax. Bound user routines are left untouched even when their SQL names resemble an old compiler marker.
    #[doc(hidden)]
    pub fn upgrade_legacy_serialized_dispatch(
        display_name: &mut String,
        binding: &mut Option<Self>,
    ) -> bool {
        let Some(dispatch) = Self::legacy_serialized_dispatch(display_name, binding.as_ref())
        else {
            return false;
        };
        if let Some(binding) = binding {
            binding.dispatch = Some(dispatch);
            binding.name.as_ref().clone_into(display_name);
        } else {
            let upgraded = Self::dispatched(dispatch);
            upgraded.name.as_ref().clone_into(display_name);
            *binding = Some(upgraded);
        }
        true
    }

    pub(crate) fn legacy_serialized_dispatch(
        display_name: &str,
        binding: Option<&Self>,
    ) -> Option<FunctionDispatch> {
        if Self::accepts_legacy_dispatch(binding) {
            binding
                .and_then(Self::legacy_conditional)
                .or_else(|| FunctionDispatch::from_legacy_serialized_name(display_name))
        } else {
            None
        }
    }

    /// The input collation a collation-dependent built-in runs with: the retained selection, or the database default collation when none was recorded.
    #[must_use]
    pub fn selected_input_collation(binding: Option<&Self>) -> u32 {
        binding.and_then(|binding| binding.input_collation).map_or(
            crate::catalog::collations::DEFAULT_COLLATION_OID as u32,
            |selected| selected.oid(),
        )
    }

    /// Replace the binding of an analyzed call with a later structural or overload selection. Later binding passes do not observe argument collations, so the selection keeps the input collation analysis retained.
    pub fn rebind(binding: &mut Option<Self>, mut selected: Self) {
        if selected.input_collation.is_none() {
            selected.input_collation = binding.as_ref().and_then(|binding| binding.input_collation);
        }
        // Resolving the procedure's invocation contract must keep the operator that selected it.
        if let Some(previous) = binding {
            if (previous.operator_oid().is_some() || previous.sql_value().is_some())
                && selected.value_binding.is_none()
                && ((previous.object_id.is_some() && previous.object_id == selected.object_id)
                    || (previous.builtin_oid.is_some()
                        && previous.builtin_oid == selected.builtin_oid))
            {
                selected.value_binding = previous.value_binding.take();
            }
        }
        *binding = Some(selected);
    }

    /// A built-in call that analysis selected by name, without a registered catalog signature, retained so its input collation reaches execution.
    #[must_use]
    pub fn builtin_by_name(
        name: &str,
        input_collation: Option<crate::catalog::collations::CollationSelection>,
    ) -> Self {
        Self::builtin_with_oid(
            name,
            crate::catalog::builtin_routines::named_routine_oid(name),
            input_collation,
        )
    }

    /// Preserve the selected built-in identity while the resolver decorates its invocation.
    pub fn catalog_procedure(
        builtin: crate::catalog::builtin_routines::BuiltinRoutineIdentity,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, crate::SQLError> {
        let binding = Self::builtin_with_oid(builtin.name, Some(builtin.nonzero_oid()), None);
        Ok(binding.clone_with_control(control)?)
    }

    pub(crate) fn builtin_with_oid(
        name: impl Into<Box<str>>,
        builtin_oid: Option<std::num::NonZeroU32>,
        input_collation: Option<crate::catalog::collations::CollationSelection>,
    ) -> Self {
        Self {
            object_id: None,
            builtin_oid,
            name: name.into(),
            argument_types: Vec::new(),
            builtin: true,
            dispatch: None,
            invocation: None,
            value_binding: None,
            resolution_error: None,
            input_collation,
        }
    }

    /// Admit a dynamically selected built-in name before constructing its retained binding.
    pub(crate) fn builtin_by_name_with_control(
        name: &str,
        input_collation: Option<crate::catalog::collations::CollationSelection>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Produced<Self>, crate::SQLError> {
        let builtin_oid =
            crate::catalog::builtin_routines::named_routine_oid_with_control(name, control)?;
        let (name, memory) = control
            .copy_text(name)?
            .into_boxed_str(control)?
            .into_parts();
        Ok(control.finish(
            Self {
                object_id: None,
                builtin_oid,
                name,
                argument_types: Vec::new(),
                builtin: true,
                dispatch: None,
                invocation: None,
                value_binding: None,
                resolution_error: None,
                input_collation,
            },
            memory,
        )?)
    }

    /// Return whether this binding marks a polymorphic syntax expression whose argument types must be inferred from its operands.
    #[must_use]
    pub fn is_polymorphic_builtin_syntax(&self) -> bool {
        self.conditional_expression().is_some()
    }

    pub fn conditional_expression(&self) -> Option<ConditionalExpression> {
        match self.dispatch {
            Some(FunctionDispatch::Conditional(kind)) => Some(kind),
            _ => None,
        }
    }

    pub(crate) fn with_stored_dispatch(
        mut self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Self, super::stored_input::InputError> {
        let fixed_oid = self
            .dispatch
            .and_then(FunctionDispatch::fixed_procedure_oid);
        if let Some(oid) = fixed_oid {
            if self
                .builtin_oid
                .replace(oid)
                .is_some_and(|stored| stored != oid)
            {
                return Err(super::stored_input::InputError::Invalid);
            }
        }
        if let Some(oid) = self.builtin_oid {
            let canonical =
                crate::catalog::builtin_routines::fixed_procedure_dispatch(i64::from(oid.get()));
            if !self.builtin
                || self.object_id.is_some()
                || self.resolution_error.is_some()
                || crate::catalog::builtin_routines::builtin_routine_identity(oid.get()).is_none()
                || (self.dispatch.is_some()
                    && (fixed_oid.is_some() || canonical.is_some())
                    && self.dispatch != canonical)
            {
                return Err(super::stored_input::InputError::Invalid);
            }
        }
        if self.builtin
            && self.object_id.is_none()
            && self.builtin_oid.is_none()
            && self
                .dispatch
                .is_none_or(FunctionDispatch::retains_procedure_signature)
            && self.resolution_error.is_none()
        {
            self.builtin_oid = crate::catalog::builtin_routines::declaration_oid(
                &self.name,
                &self.argument_types,
                control,
            )
            .map_err(|error| {
                error.native_resource_error().map_or(
                    super::stored_input::InputError::Invalid,
                    super::stored_input::InputError::Resource,
                )
            })?;
        }
        if self.dispatch.is_none() {
            self.dispatch = match self.builtin_oid {
                Some(oid) => {
                    crate::catalog::builtin_routines::fixed_procedure_dispatch(i64::from(oid.get()))
                }
                None => self.legacy_conditional(),
            };
        }
        Ok(self)
    }

    pub(crate) fn legacy_conditional(&self) -> Option<FunctionDispatch> {
        if self.builtin
            && self.dispatch.is_none()
            && self.argument_types.is_empty()
            && self.object_id.is_none()
            && self.resolution_error.is_none()
            && self.invocation.is_none()
            && self.value_binding.is_none()
        {
            ConditionalExpression::from_parser_name(&self.name).map(FunctionDispatch::Conditional)
        } else {
            None
        }
    }

    /// Return whether an unqualified local name belongs to `PostgreSQL`'s polymorphic function-like syntax expressions.
    #[must_use]
    pub fn is_polymorphic_builtin_syntax_name(name: &str) -> bool {
        ConditionalExpression::from_parser_name(name).is_some()
    }
}

pub type GeneratedFunctionDependency = FunctionBinding;
