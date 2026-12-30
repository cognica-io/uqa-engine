//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE defines comparison procedures and their operators in the same namespace.
//! Derive catalog links, procedure lookup and execution from one typed signature.

use uqa_core::agtype::arithmetic::Arithmetic;
mod access;
mod index;
use super::super::operator_support as estimate;
use super::{AGEBaseType, AGEFunction, LazyLock, AG_CATALOG_SCHEMA};
use crate::{
    ast::ComparisonOperator as Op,
    catalog::{
        composite_type::age_composite,
        oids::{binary_signature_oid, schema_oid},
        operators::{
            declared::{
                OperatorArguments, OperatorImplementation, OperatorLinks, OperatorSymbol,
                StoredOperator,
            },
            OperandType as Native,
        },
    },
    SQLError,
};
pub(crate) use index::AGEIndexFamily;
use std::num::NonZeroU32;
use uqa_core::{
    agtype::{self, CypherResultType as T, EntityField},
    catalog_role::RoleIdentity,
    memory::ProductionControl,
    Value,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operand {
    Graph(T),
    Scalar(Native),
}
use Operand::{Graph, Scalar};
impl Operand {
    const fn name(self) -> &'static str {
        match self {
            Graph(kind) => kind.name(),
            Scalar(ty) => ty.catalog_name(),
        }
    }

    fn oid(self) -> u32 {
        match self {
            Scalar(ty) => ty as u32,
            Graph(T::AGType) => AGEBaseType::Value.oid(),
            Graph(T::GraphID) => AGEBaseType::GraphID.oid(),
            Graph(kind) => age_composite(kind).expect("declared AGE record").oid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AGEOperator {
    inputs: [Operand; 2],
    operation: Operation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Compare(Op),
    Arithmetic(Arithmetic),
    Negate,
    Access(Access),
}
const AG: Operand = Graph(T::AGType);
const MISSING: Operand = Scalar(Native::Absent);

macro_rules! access_operators {
  ($($kind:ident=>($token:literal, $right:expr, $name:literal, $result:ident)),+ $(,)?)=>{
    #[derive(Clone,Copy,Debug,PartialEq,Eq)]
    pub(crate) enum Access {$($kind),+}
    impl Access {
      const OPERATORS:&[AGEOperator]=&[$(AGEOperator{inputs:[AG,$right],operation:Operation::Access(Self::$kind)}),+];
      const fn symbol(self)->&'static str {match self {$(Self::$kind=>$token),+}}
      const fn name(self)->&'static str {match self {$(Self::$kind=>$name),+}}
      const fn output(self)->T {match self {$(Self::$kind=>T::$result),+}}
    }
  }
}

access_operators! {
    Key=>("->",Scalar(Native::Text),"agtype_object_field",AGType),
    KeyText=>("->>",Scalar(Native::Text),"agtype_object_field_text",Text),
    Index=>("->",Scalar(Native::Int4),"agtype_array_element",AGType),
    IndexText=>("->>",Scalar(Native::Int4),"agtype_array_element_text",Text),
    Field=>("->",AG,"agtype_object_field_agtype",AGType),
    FieldText=>("->>",AG,"agtype_object_field_text_agtype",Text),
    Path=>("#>",AG,"agtype_extract_path",AGType),
    PathText=>("#>>",AG,"agtype_extract_path_text",Text),
    Contains=>("@>",AG,"agtype_contains",Boolean),
    ContainedBy=>("<@",AG,"agtype_contained_by",Boolean),
    ContainsTop=>("@>>",AG,"agtype_contains_top_level",Boolean),
    ContainedByTop=>("<<@",AG,"agtype_contained_by_top_level",Boolean),
    KeyExists=>("?",Scalar(Native::Text),"agtype_exists",Boolean),
    Exists=>("?",AG,"agtype_exists_agtype",Boolean),
    AllKeys=>("?&",Scalar(Native::TextArray),"agtype_exists_all",Boolean),
    All=>("?&",AG,"agtype_exists_all_agtype",Boolean),
    AnyKey=>("?|",Scalar(Native::TextArray),"agtype_exists_any",Boolean),
    Any=>("?|",AG,"agtype_exists_any_agtype",Boolean),
    Concat=>("||",AG,"agtype_concat",AGType),
    Match=>("=~",AG,"age_eq_tilde",AGType),
}
const NUMERIC: &[Native] = &[
    Native::Int2,
    Native::Int4,
    Native::Int8,
    Native::Float4,
    Native::Float8,
    Native::Numeric,
];
const PAIRS: [[Operand; 2]; 2 + 2 * NUMERIC.len()] = {
    let mut pairs = [[Graph(T::AGType); 2]; 2 + 2 * NUMERIC.len()];
    pairs[1] = [Graph(T::GraphID); 2];
    let mut i = 0;
    while i < NUMERIC.len() {
        pairs[2 + 2 * i][0] = Scalar(NUMERIC[i]);
        pairs[3 + 2 * i][1] = Scalar(NUMERIC[i]);
        i += 1;
    }
    pairs
};
const RECORDS: &[T] = &[T::Vertex, T::Edge];
const EQUALITY: &[Op] = &[Op::Equal, Op::NotEqual];
const SCALARS: usize = PAIRS.len() * Op::OPERATORS.len();
const COMPARISONS: usize = SCALARS + RECORDS.len() * EQUALITY.len();
const ARITHMETIC: usize = (PAIRS.len() - 1) * Arithmetic::MIXED.len();
const COUNT: usize = COMPARISONS + ARITHMETIC + 2 + Access::OPERATORS.len();

impl AGEOperator {
    pub(super) const ALL: [Self; COUNT] = {
        let mut rows = [Self {
            inputs: [MISSING, AG],
            operation: Operation::Negate,
        }; COUNT];
        let mut i = 0;
        while i < COMPARISONS {
            let (inputs, op) = if i < SCALARS {
                (
                    PAIRS[i / Op::OPERATORS.len()],
                    Op::OPERATORS[i % Op::OPERATORS.len()],
                )
            } else {
                let j = i - SCALARS;
                (
                    [Graph(RECORDS[j / EQUALITY.len()]); 2],
                    EQUALITY[j % EQUALITY.len()],
                )
            };
            rows[i] = Self {
                inputs,
                operation: Operation::Compare(op),
            };
            i += 1;
        }
        let mut p = 0;
        while p < PAIRS.len() {
            if !matches!(PAIRS[p], [Graph(T::GraphID), Graph(T::GraphID)]) {
                let mut j = 0;
                while j < Arithmetic::MIXED.len() {
                    rows[i] = Self {
                        inputs: PAIRS[p],
                        operation: Operation::Arithmetic(Arithmetic::MIXED[j]),
                    };
                    i += 1;
                    j += 1;
                }
            }
            p += 1;
        }
        rows[i] = Self {
            inputs: [AG, AG],
            operation: Operation::Arithmetic(Arithmetic::Power),
        };
        i += 1;
        rows[i] = Self {
            inputs: [MISSING, AG],
            operation: Operation::Negate,
        };
        i += 1;
        let mut j = 0;
        while j < Access::OPERATORS.len() {
            rows[i + j] = Access::OPERATORS[j];
            j += 1;
        }
        rows
    };

    pub(super) fn result_type(self) -> crate::ColumnType {
        match self.operation {
            Operation::Compare(_) => crate::ColumnType::Boolean,
            Operation::Access(access) => super::casts::output_type(access.output()),
            _ => AGEBaseType::Value.column_type(),
        }
    }
    pub(super) const fn strict(self) -> bool {
        !matches!(self.operation, Operation::Access(Access::Match))
    }
    pub(super) const fn volatility(self) -> &'static str {
        match self.operation {
            Operation::Arithmetic(_)
            | Operation::Negate
            | Operation::Access(Access::Match | Access::Concat) => "s",
            _ => "i",
        }
    }

    const fn symbol(self) -> &'static str {
        match self.operation {
            Operation::Compare(op) => op.binary().sql(),
            Operation::Arithmetic(op) => op.symbol(),
            Operation::Negate => Arithmetic::Subtract.symbol(),
            Operation::Access(op) => op.symbol(),
        }
    }
    pub(super) const fn name(self) -> &'static str {
        let op = match self.operation {
            Operation::Compare(op) => op,
            Operation::Arithmetic(op) => {
                return op.function(matches!(self.inputs, [Scalar(_), _] | [_, Scalar(_)]))
            }
            Operation::Negate => return "agtype_neg",
            Operation::Access(op) => return op.name(),
        };
        macro_rules! names {
            ($prefix:literal) => {
                match op {
                    Op::Equal => concat!($prefix, "_eq"),
                    Op::NotEqual => concat!($prefix, "_ne"),
                    Op::Less => concat!($prefix, "_lt"),
                    Op::LessEqual => concat!($prefix, "_le"),
                    Op::Greater => concat!($prefix, "_gt"),
                    Op::GreaterEqual => concat!($prefix, "_ge"),
                }
            };
        }
        match self.inputs {
            [Scalar(_), _] | [_, Scalar(_)] => names!("agtype_any"),
            [Graph(T::GraphID), _] => names!("graphid"),
            [Graph(T::Vertex), _] => names!("vertex"),
            [Graph(T::Edge), _] => names!("edge"),
            _ => names!("agtype"),
        }
    }

    pub(super) const fn implementation(self) -> super::Implementation {
        use super::Implementation::{C, SQL};
        match (self.inputs[0], self.operation) {
            (Graph(T::Edge | T::Vertex), Operation::Compare(Op::Equal)) => {
                SQL(" SELECT $1.id = $2.id ")
            }
            (Graph(T::Edge | T::Vertex), Operation::Compare(Op::NotEqual)) => {
                SQL(" SELECT $1.id <> $2.id ")
            }
            _ => C(self.name()),
        }
    }

    pub(super) const fn oid(self, kind: &str, name: &str) -> i64 {
        binary_signature_oid(
            kind,
            AG_CATALOG_SCHEMA,
            name,
            [self.inputs[0].name(), self.inputs[1].name()],
        )
    }

    pub(super) fn arguments(self) -> &'static [i64] {
        static TYPES: LazyLock<[[i64; 2]; COUNT]> = LazyLock::new(|| {
            AGEOperator::ALL.map(|entry| entry.inputs.map(|ty| i64::from(ty.oid())))
        });
        let types = &TYPES[Self::ALL
            .iter()
            .position(|entry| *entry == self)
            .expect("declared AGE operator")];
        &types[usize::from(self.inputs[0] == MISSING)..]
    }

    fn operator(self) -> StoredOperator {
        let id = |oid: i64| {
            u32::try_from(oid)
                .ok()
                .and_then(NonZeroU32::new)
                .expect("catalog identity")
        };
        let link = |operation, reversed| {
            let mut target = Self { operation, ..self };
            if reversed {
                target.inputs.reverse();
            }
            Some(id(target.oid("operator", target.symbol())))
        };
        let (commutator, negator) = match self.operation {
            Operation::Compare(op) => {
                let negated = match op {
                    Op::Equal => Op::NotEqual,
                    Op::NotEqual => Op::Equal,
                    Op::Less => Op::GreaterEqual,
                    Op::LessEqual => Op::Greater,
                    Op::Greater => Op::LessEqual,
                    Op::GreaterEqual => Op::Less,
                };
                (
                    link(Operation::Compare(op.commuted()), true),
                    link(Operation::Compare(negated), false),
                )
            }
            Operation::Arithmetic(Arithmetic::Add | Arithmetic::Multiply) => {
                (link(self.operation, true), None)
            }
            Operation::Access(access) => {
                let commuted = match access {
                    Access::Contains => Some(Access::ContainedBy),
                    Access::ContainedBy => Some(Access::Contains),
                    Access::ContainsTop => Some(Access::ContainedByTop),
                    Access::ContainedByTop => Some(Access::ContainsTop),
                    _ => None,
                };
                (
                    commuted.and_then(|op| link(Operation::Access(op), true)),
                    None,
                )
            }
            _ => (None, None),
        };
        let estimates = match self.operation {
            Operation::Compare(op) => Some(match op {
                Op::Equal => (estimate::EQSEL, estimate::EQJOINSEL),
                Op::NotEqual => (estimate::NEQSEL, estimate::NEQJOINSEL),
                Op::Less => (estimate::SCALARLTSEL, estimate::SCALARLTJOINSEL),
                Op::LessEqual => (estimate::SCALARLESEL, estimate::SCALARLEJOINSEL),
                Op::Greater => (estimate::SCALARGTSEL, estimate::SCALARGTJOINSEL),
                Op::GreaterEqual => (estimate::SCALARGESEL, estimate::SCALARGEJOINSEL),
            }),
            Operation::Access(op) if op.output() == T::Boolean => {
                Some((estimate::CONTSEL, estimate::CONTJOINSEL))
            }
            _ => None,
        };
        let (restriction, join) = estimates.map_or((None, None), |(filter, join)| {
            (Some(id(filter.oid)), Some(id(join.oid)))
        });
        let [lhs, rhs] = self.inputs;
        let equality = matches!(self.operation, Operation::Compare(Op::Equal));
        let graph_ids = self.inputs == [Graph(T::GraphID); 2];
        StoredOperator {
            oid: id(self.oid("operator", self.symbol())),
            namespace: id(schema_oid(AG_CATALOG_SCHEMA)),
            symbol: OperatorSymbol::new(self.symbol()).expect("declared AGE operator token"),
            owner: RoleIdentity::BOOTSTRAP,
            arguments: OperatorArguments {
                left: NonZeroU32::new(lhs.oid()),
                right: id(i64::from(rhs.oid())),
            },
            links: OperatorLinks {
                commutator,
                negator,
            },
            implementation: Some(OperatorImplementation {
                function: id(AGEFunction::Operator(self).oid()),
                result: id(crate::catalog::type_metadata::pg_type_oid(
                    &self.result_type(),
                )),
                restriction,
                join,
                hashes: equality && (graph_ids || self.inputs == [AG, AG]),
                merges: equality && graph_ids,
            }),
            temporary: false,
        }
    }

    pub fn operators() -> &'static [StoredOperator] {
        static ROWS: LazyLock<Vec<StoredOperator>> = LazyLock::new(|| {
            AGEOperator::ALL
                .into_iter()
                .map(AGEOperator::operator)
                .collect()
        });
        &ROWS
    }

    pub(crate) fn apply(
        self,
        values: &[Value],
        engine: Option<&dyn crate::expr::EngineHook>,
        control: &ProductionControl<'_>,
    ) -> Result<Value, SQLError> {
        if values.iter().any(|v| matches!(v, Value::Null)) {
            return Ok(Value::Null);
        }
        let (left, right) = match values {
            [left, right] if self.inputs[0] != MISSING => (left, right),
            [right] if self.inputs[0] == MISSING => (&Value::Null, right),
            _ => return Err(SQLError::Internal("invalid AGE operator arity".into())),
        };
        let pick = |ty: Operand, value: &Value| {
            let field;
            let selected = match (ty, value) {
                (Graph(T::Vertex | T::Edge), Value::Datum(datum)) => {
                    field = crate::expr::datums::read_composite_field_with_control(
                        datum,
                        EntityField::ID.name(),
                        engine.and_then(crate::expr::EngineHook::composite_types),
                        control,
                    )?;
                    &*field
                }
                (Graph(T::Vertex | T::Edge), Value::Record(row)) => row
                    .iter()
                    .find_map(|(name, field)| (name == EntityField::ID.name()).then_some(field))
                    .ok_or_else(|| SQLError::TypeMismatch("expected graphid field".into()))?,
                _ => value,
            };
            if let Value::Datum(datum) = selected {
                crate::expr::datums::read_with_catalog_and_control(datum, engine, control)
            } else {
                Ok(control.copy_value(selected)?)
            }
        };
        let a = pick(self.inputs[0], left)?;
        let b = pick(self.inputs[1], right)?;
        if let Operation::Compare(op) = self.operation {
            if matches!(*a, Value::Null) || matches!(*b, Value::Null) {
                return Ok(Value::Null);
            }
            return Ok(Value::Bool(op.accepts(Self::order(&a, &b, control)?)));
        }
        let decoded = |operand: Operand, value: &Value| -> Result<_, SQLError> {
            match (operand, agtype::rendered(value)) {
                (AG, Some(text)) => Ok(Some(AGEFunction::decode(text, control)?)),
                _ => Ok(None),
            }
        };
        let a_graph = decoded(self.inputs[0], &a)?;
        let b_graph = decoded(self.inputs[1], &b)?;
        let left = a_graph.as_deref().unwrap_or(&a);
        let right = b_graph.as_deref().unwrap_or(&b);
        let result = match self.operation {
            Operation::Compare(_) => unreachable!(),
            Operation::Access(operation) => return operation.apply(left, right, control),
            Operation::Negate => agtype::arithmetic::negate(right)?,
            Operation::Arithmetic(op) => {
                let x = real_operand(self.inputs[0], left, control)?;
                let y = real_operand(self.inputs[1], right, control)?;
                op.apply(x.as_deref().unwrap_or(left), y.as_deref().unwrap_or(right))?
            }
        };
        Ok(if result == Value::Null {
            Value::Null
        } else {
            Value::Str(agtype::render(&result))
        })
    }

    pub(crate) fn order(
        left: &Value,
        right: &Value,
        control: &ProductionControl<'_>,
    ) -> Result<std::cmp::Ordering, SQLError> {
        agtype::compare_sql(left, right, control).map_err(read_error)
    }
}
impl AGEFunction {
    pub(crate) fn decode(
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<uqa_core::memory::Budgeted<Value>, SQLError> {
        agtype::decode_with_control(text, control).map_err(read_error)
    }
}
fn read_error(error: uqa_core::json::JSONReadError) -> SQLError {
    use uqa_core::json::JSONReadError;
    match error {
        JSONReadError::Cancelled(error) => error.into(),
        JSONReadError::Memory(error) => error.into(),
        JSONReadError::Malformed { .. } | JSONReadError::InvalidJSON => SQLError::Routine {
            sqlstate: "22P02".into(),
            message: "invalid input syntax for type agtype".into(),
        },
    }
}

/// AGE imports a SQL real through the type's output function. Finite
/// spellings become graph numerics and nonfinite spellings become strings.
fn real_operand(
    input: Operand,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<Value>>, SQLError> {
    let (Scalar(Native::Float4), Value::Float(value)) = (input, value) else {
        return Ok(None);
    };
    let text = crate::expr::format_real_with_control(*value as f32, control)?;
    let (value, memory) = if value.is_finite() {
        let (number, memory) = uqa_core::DecimalValue::parse_with_control(&text, control)?
            .ok_or_else(|| SQLError::Internal("real output is not a numeric literal".into()))?
            .into_parts();
        (Value::Decimal(number), memory)
    } else {
        let (text, memory) = text.into_parts();
        (Value::Str(text), memory)
    };
    Ok(Some(control.finish(value, memory)?))
}
