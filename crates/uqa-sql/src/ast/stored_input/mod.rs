//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored SQL declarations consume one admitted JSON cursor in their original order.

#[cfg(test)]
pub(crate) use uqa_sql_types::ast::stored_input::test_control;

mod acl;
mod fields;
mod identities;
mod native_values;
mod values;
pub(crate) use native_values::Values;
mod objects;
mod parts;
pub(crate) use parts::Parts;
use uqa_core::{
    json::JSONToken,
    memory::{Produced, ProductionControl},
};
pub(crate) use uqa_sql_types::ast::stored_input::{
    boolean, invalid, number, optional, unit, unit_name, Input as TypeInput, InputError,
};

/// Select a field from either of the stored declaration's Serde representations.
pub(in crate::ast) fn projected_field<'a>(
    value: uqa_core::json::JsonValue<'a>,
    fields: &[&str],
    name: &str,
) -> Result<Option<uqa_core::json::JsonValue<'a>>, uqa_core::json::JsonInputError> {
    if let Some(mut items) = value.elements() {
        let position = fields
            .iter()
            .position(|&field| field == name)
            .expect("declared field");
        Ok(items.nth(position))
    } else if value.kind() == uqa_core::json::JsonValueKind::Object {
        Ok(value.get(name))
    } else {
        Err(uqa_core::json::JsonInputError::Invalid)
    }
}

/// Describe the Serde shape in errors from both streaming and projected SQL readers.
macro_rules! struct_expectation {
    ($ty:ident as $owner:ident) => {
        $crate::ast::stored_input::struct_expectation!($owner)
    };
    ($ty:ident) => {
        concat!("struct ", stringify!($ty))
    };
    ($ty:ident::$variant:ident) => {
        concat!(
            "struct variant ",
            stringify!($ty),
            "::",
            stringify!($variant)
        )
    };
}
pub(crate) use struct_expectation;

/// The declaration reader extends the type cursor with SQL syntax and expression decoders.
pub(crate) struct Input<'a, 'c>(TypeInput<'a, 'c>);

impl<'a, 'c> std::ops::Deref for Input<'a, 'c> {
    type Target = TypeInput<'a, 'c>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for Input<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl<'a, 'c> AsMut<TypeInput<'a, 'c>> for Input<'a, 'c> {
    fn as_mut(&mut self) -> &mut TypeInput<'a, 'c> {
        &mut self.0
    }
}
impl<'a, 'c> Input<'a, 'c> {
    pub fn column(
        &mut self,
        token: JSONToken<'a>,
    ) -> Result<Produced<crate::ColumnType>, InputError> {
        self.0.column(token)
    }
    pub fn new(text: &'a str, control: ProductionControl<'c>) -> Self {
        Self(TypeInput::new(text, control))
    }
    pub fn with_depth(text: &'a str, control: ProductionControl<'c>, depth: usize) -> Self {
        Self(TypeInput::with_depth(text, control, depth))
    }
    pub fn from_content(text: &'a str, control: ProductionControl<'c>) -> Self {
        Self(TypeInput::from_content(text, control))
    }
    pub fn content_at_depth(text: &'a str, control: ProductionControl<'c>, depth: usize) -> Self {
        Self(TypeInput::content_at_depth(text, control, depth))
    }
    pub fn replay_at(&self, text: &'a str, depth: usize) -> Self {
        Self(self.0.replay_at(text, depth))
    }
    pub fn content_child(&mut self, token: JSONToken<'a>) -> Result<Self, InputError> {
        self.0.content_child(token).map(Self)
    }
}
