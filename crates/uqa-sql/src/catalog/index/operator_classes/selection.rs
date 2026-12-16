//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve a written or inherited index key class once per key.
//! The access method and input are part of the lookup, including on rebuild.

use super::{btree::binding, default_btree_operator_class, require_default_key_class};
use crate::{
    ast::CastContext,
    catalog::{
        access_methods::{AccessMethod, BTREE, HASH},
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

impl IndexSupport {
    /// Namespace resolution belongs to the statement's catalog. Default selection
    /// uses all namespaces, independently of the search path.
    pub fn bind_key_class(
        &self,
        method: AccessMethod,
        ty: &ColumnType,
        selection: ClassSelection<'_>,
        casts: &Casts,
        resolve: impl FnOnce(&str) -> Result<u32, SQLError>,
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
            return Err(binding::input_error(
                ty,
                name.unwrap_or(class.identity.name),
                &control,
            )?);
        }
        Ok(Some(oid))
    }

    pub fn default_key_class(
        &self,
        method: AccessMethod,
        ty: &ColumnType,
        casts: &Casts,
    ) -> Result<Option<u32>, SQLError> {
        if method != BTREE && method != HASH {
            return Ok(None);
        }
        let source = base_type(ty);
        let oid = pg_type_oid(source);
        let candidates = || {
            self.classes()
                .filter(|row| row.default && row.identity.method == method.oid.0)
        };
        if let Some(row) = candidates().find(|row| i64::from(row.input) == oid) {
            return Ok(Some(row.identity.oid));
        }
        // Native aliases and polymorphic families share the built-in selector.
        let builtin = (method == BTREE)
            .then(|| default_btree_operator_class(source))
            .flatten();
        if self.is_empty() && casts.is_empty() {
            require_default_key_class(ty, method)?;
            return Ok(builtin.map(|class| class.oid));
        }
        let mut matches = Choices::default();
        let mut preferred = Choices::default();
        for row in candidates() {
            if builtin.is_none_or(|class| class.oid != row.identity.oid)
                && !accepts(row, source, casts, &ProductionControl::uncontrolled())?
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
            (_, Choices::None) => {
                require_default_key_class(ty, method)?;
                Ok(None)
            }
            _ => Err(super::missing_operator_class(
                &ty.display_name(),
                method.name,
            )),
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
    binding::accepts_input(row.input, ty, control)
}
