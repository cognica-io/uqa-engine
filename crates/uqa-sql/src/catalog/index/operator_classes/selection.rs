//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve a written or inherited index key class once per key.
//! The access method and input are part of the lookup, including on rebuild.

use super::{
    btree::binding, default_btree_operator_class, missing_operator_class, uses_native_ordering,
};
use crate::{
    ast::CastContext,
    catalog::{
        access_methods::{AccessMethod, BTREE, GIN},
        casts::{CastConversion, CastKey, Casts},
        index::operator_families::{declared::IndexSupport, rows::ClassRow},
        type_metadata::pg_type_oid,
    },
    type_resolution::{base_type, routine_type_category, routine_type_is_preferred},
    ColumnType, SQLError,
};
use uqa_core::memory::ProductionControl;

#[derive(Clone, Copy)]
pub enum ClassSelection<'a> {
    Default,
    Named(&'a str),
    Stored(u32),
}

/// Search members selected by the default class. Each strategy can be
/// absent independently, even when a support procedure is present.
#[derive(Debug, Clone, Copy)]
pub struct DefaultBTreeOperators {
    pub class: u32,
    pub equality: Option<u32>,
    pub ascending: Option<u32>,
    pub descending: Option<u32>,
}

impl IndexSupport {
    pub fn default_btree_operators(
        &self,
        ty: &ColumnType,
        casts: &Casts,
        control: &ProductionControl<'_>,
    ) -> Result<Option<DefaultBTreeOperators>, SQLError> {
        use super::{super::operator_families::BTREE_EQUAL_STRATEGY, btree::ordering_strategy};
        control.check()?;
        let Some(oid) = self.find_default_class(BTREE, ty, casts, control)? else {
            return Ok(None);
        };
        let row = self
            .classes()
            .find(|row| row.identity.oid == oid)
            .ok_or_else(|| SQLError::Internal(format!("invalid B-tree operator class {oid}")))?;
        let mut result = DefaultBTreeOperators {
            class: oid,
            equality: None,
            ascending: None,
            descending: None,
        };
        for member in self.family_operators().filter(|member| {
            member.family == row.family
                && member.left_type == row.input
                && member.right_type == row.input
                && member.sort_family == 0
        }) {
            control.check()?;
            match member.strategy {
                BTREE_EQUAL_STRATEGY => result.equality = Some(member.operator),
                n if n == ordering_strategy(false) => result.ascending = Some(member.operator),
                n if n == ordering_strategy(true) => result.descending = Some(member.operator),
                _ => {}
            }
        }
        Ok(Some(result))
    }

    /// Namespace resolution belongs to the statement's catalog. Default selection
    /// uses all namespaces, independently of the search path.
    pub fn bind_key_class(
        &self,
        method: AccessMethod,
        ty: &ColumnType,
        selection: ClassSelection<'_>,
        casts: &Casts,
        resolve: impl FnOnce(&str) -> Result<u32, SQLError>,
        display: impl FnOnce(u32, &str) -> Result<String, SQLError>,
    ) -> Result<Option<u32>, SQLError> {
        let (oid, name) = match selection {
            ClassSelection::Default => return self.default_key_class(method, ty, casts),
            ClassSelection::Named(name) => (resolve(name)?, Some(name)),
            ClassSelection::Stored(oid) => (oid, None),
        };
        let class = self
            .classes()
            .find(|row| row.identity.oid == oid && row.identity.method == method.oid.0)
            .ok_or_else(|| {
                SQLError::Internal(format!(
                    "invalid operator class {oid} for access method {}",
                    method.name
                ))
            })?;
        let control = ProductionControl::uncontrolled();
        if !accepts(class, ty, casts, &control)? {
            let diagnostic;
            let name = if let Some(written) = name {
                written
            } else {
                diagnostic = display(oid, class.identity.name)?;
                &diagnostic
            };
            return Err(binding::input_error(ty, name, &control)?);
        }
        Ok(Some(oid))
    }

    /// Only the class selected by default for this particular key can be omitted from a reconstructed declaration.
    pub fn is_default_key_class(
        &self,
        method: AccessMethod,
        ty: &ColumnType,
        oid: u32,
        casts: &Casts,
    ) -> Result<bool, SQLError> {
        Ok(
            self.find_default_class(method, ty, casts, &ProductionControl::uncontrolled())?
                == Some(oid),
        )
    }

    pub fn default_key_class(
        &self,
        method: AccessMethod,
        ty: &ColumnType,
        casts: &Casts,
    ) -> Result<Option<u32>, SQLError> {
        // Vector fields and inverted text fields bind their keys in their own handlers.
        if method.indexes_vector_fields() || method == GIN {
            return Ok(None);
        }
        let selected =
            self.find_default_class(method, ty, casts, &ProductionControl::uncontrolled())?;
        if selected.is_none() && !(method == BTREE && uses_native_ordering(ty)) {
            return Err(missing_operator_class(&ty.display_name(), method.name));
        }
        Ok(selected)
    }

    /// Select a default without imposing an index-specific error on other consumers.
    pub fn find_default_class(
        &self,
        method: AccessMethod,
        ty: &ColumnType,
        casts: &Casts,
        control: &ProductionControl<'_>,
    ) -> Result<Option<u32>, SQLError> {
        let source = base_type(ty);
        let oid = pg_type_oid(source);
        let candidates = || {
            self.classes()
                .filter(|row| row.default && row.identity.method == method.oid.0)
        };
        for row in candidates() {
            control.check()?;
            if i64::from(row.input) == oid {
                return Ok(Some(row.identity.oid));
            }
        }
        // Native aliases and polymorphic families share the built-in selector.
        let builtin = (method == BTREE)
            .then(|| default_btree_operator_class(source))
            .flatten();
        // Only B-tree has a complete builtin selector. The other methods
        // must still match polymorphic inputs and binary casts from pg_cast.
        if method == BTREE && self.is_empty() && casts.is_empty() {
            return Ok(builtin.map(|class| class.oid));
        }
        let mut matches = Choices::default();
        let mut preferred = Choices::default();
        for row in candidates() {
            control.check()?;
            if builtin.is_none_or(|class| class.oid != row.identity.oid)
                && !accepts(row, source, casts, control)?
            {
                continue;
            }
            matches.admit(row.identity.oid);
            let target = crate::catalog::type_metadata::catalog_type_name(i64::from(row.input));
            if routine_type_is_preferred(target)
                && routine_type_category(target)
                    == routine_type_category(&crate::type_resolution::canonical_column_type_name(
                        source,
                    ))
            {
                preferred.admit(row.identity.oid);
            }
        }
        match (preferred, matches) {
            (Choices::One(oid), _) | (Choices::None, Choices::One(oid)) => Ok(Some(oid)),
            (_, Choices::None) => Ok(None),
            _ => Err(missing_operator_class(&ty.display_name(), method.name)),
        }
    }
}

#[derive(Default)]
enum Choices {
    #[default]
    None,
    One(u32),
    Multiple,
}

impl Choices {
    fn admit(&mut self, oid: u32) {
        *self = if matches!(self, Self::None) {
            Self::One(oid)
        } else {
            Self::Multiple
        };
    }
}

fn accepts(
    row: ClassRow<'_>,
    ty: &ColumnType,
    casts: &Casts,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let source = pg_type_oid(base_type(ty));
    let cast = u32::try_from(source)
        .ok()
        .and_then(|oid| CastKey::new(oid, row.input))
        .and_then(|key| casts.get(&key));
    if let Some(cast) = cast {
        return Ok(
            cast.context == CastContext::Implicit && cast.conversion == CastConversion::Binary
        );
    }
    crate::type_resolution::binary_coercible_to_oid(row.input, ty, control)
}
