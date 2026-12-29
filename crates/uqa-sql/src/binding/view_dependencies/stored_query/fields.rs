//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read positional field names from the same Serde declarations that decode stored plans.
//! A declaration supplies its static names before visiting any values. Stop at that
//! boundary, so inspecting a layout never constructs a plan or reads a child.

use super::{Role, StoredFunctionSite};
use crate::{
    ast::WindowDefinition,
    ir::{ScalarOrder, ScalarWindowFrame, ScalarWindowSpec},
    plan::{
        CTECyclePlan, ExpressionPlan, OrderPlan, ProjectionPlan, QueryBlockPlan, QueryPlan,
        RelationalPlan, SourcePlan, TableFunctionPlan,
    },
    ScalarExpr,
};
use serde::de::{
    value::BorrowedStrDeserializer, Deserialize, DeserializeSeed, Deserializer, EnumAccess,
    VariantAccess, Visitor,
};
use std::sync::LazyLock;

type Names = &'static [&'static str];

#[derive(Debug, thiserror::Error)]
#[error("expected a stored record declaration")]
struct Fields(Names);

impl serde::de::Error for Fields {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Self(&[])
    }
}

struct Declaration(&'static str);

impl<'de> Deserializer<'de> for Declaration {
    type Error = Fields;

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        names: Names,
        _: V,
    ) -> Result<V::Value, Fields> {
        Err(Fields(names))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: Names,
        visitor: V,
    ) -> Result<V::Value, Fields> {
        visitor.visit_enum(self)
    }

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Fields> {
        Err(Fields(&[]))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map identifier ignored_any
    }
}

impl<'de> EnumAccess<'de> for Declaration {
    type Error = Fields;
    type Variant = Self;

    fn variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<(S::Value, Self), Fields> {
        let variant = seed.deserialize(BorrowedStrDeserializer::<Fields>::new(self.0))?;
        Ok((variant, self))
    }
}

impl<'de> VariantAccess<'de> for Declaration {
    type Error = Fields;

    fn struct_variant<V: Visitor<'de>>(self, names: Names, _: V) -> Result<V::Value, Fields> {
        Err(Fields(names))
    }

    fn unit_variant(self) -> Result<(), Fields> {
        Err(Fields(&[]))
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, _: S) -> Result<S::Value, Fields> {
        Err(Fields(&[]))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, _: V) -> Result<V::Value, Fields> {
        Err(Fields(&[]))
    }
}

macro_rules! fields {
    ($ty:ty $(, $variant:ident)?) => {{
        static NAMES: LazyLock<Names> = LazyLock::new(|| {
            let Err(Fields(names)) = <$ty>::deserialize(Declaration(stringify!($($variant)?))) else {
                unreachable!("a declaration reads no values")
            };
            assert!(!names.is_empty(), "expected a record with declared fields");
            names
        });
        *NAMES
    }};
}

impl Role {
    pub(super) fn fields(self) -> Names {
        match self {
            Self::Query => fields!(QueryPlan),
            Self::ExpressionPlan => fields!(ExpressionPlan),
            Self::Block => fields!(QueryBlockPlan),
            Self::Cycle => fields!(CTECyclePlan),
            Self::Projection => fields!(ProjectionPlan),
            Self::Order => fields!(OrderPlan),
            Self::ScalarOrder => fields!(ScalarOrder),
            Self::SetOperation => fields!(RelationalPlan, SetOp),
            Self::Values => fields!(RelationalPlan, Values),
            Self::SourceValues => fields!(SourcePlan, Values),
            Self::Join => fields!(SourcePlan, Join),
            Self::Subquery => fields!(SourcePlan, Subquery),
            Self::FunctionGroup => fields!(SourcePlan, FunctionGroup),
            Self::GroupMember => fields!(TableFunctionPlan),
            Self::Call(StoredFunctionSite::From) => fields!(SourcePlan, Function),
            Self::Call(StoredFunctionSite::Expression) => fields!(ScalarExpr, Func),
            Self::Call(StoredFunctionSite::Window) => fields!(ScalarExpr, WindowCall),
            Self::Binary => fields!(ScalarExpr, Binary),
            Self::IsNull => fields!(ScalarExpr, IsNull),
            Self::Collated => fields!(ScalarExpr, Collated),
            Self::InSubquery => fields!(ScalarExpr, InSubquery),
            Self::QuantifiedSubquery => fields!(ScalarExpr, QuantifiedSubquery),
            Self::Cast => fields!(ScalarExpr, Cast),
            Self::Between => fields!(ScalarExpr, Between),
            Self::InList => fields!(ScalarExpr, InList),
            Self::Case => fields!(ScalarExpr, Case),
            Self::CompositeRow => fields!(ScalarExpr, CompositeRow),
            Self::WindowDefinition => fields!(WindowDefinition<ScalarWindowSpec>),
            Self::Window => fields!(ScalarWindowSpec),
            Self::Frame => fields!(ScalarWindowFrame),
            // Tagged objects, scalars and lists have no positional struct fields.
            _ => &[],
        }
    }
}
