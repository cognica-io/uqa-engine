//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind a cast to the two type identities and its implementation in the DDL transaction.

pub mod persistence;
mod procedure;

use super::{
    identity::reserve_new_catalog_oid,
    projection,
    type_support::{self, error, TypeSupportContext, TypeSupportPublication},
    CatalogReadView,
};
use crate::schema::{deletion::perform_deletion, types::lock_and_resolve};
use std::num::NonZeroU32;
use uqa_sql::{
    ast::{
        CastImplementation, CastTarget, CreateCast, DropCast, RelationPersistence, RoleAttribute,
    },
    catalog::{
        casts::{binary_compatible, CastConversion, CastKey, StoredCast},
        dependencies::{ObjectAddress, CAST_CLASS},
        range_type::StoredRange,
        roles::identity::RoleSubject,
    },
    schema::type_objects::ResolvedTypeObject,
    type_resolution::{builtin_casts, CastCatalogRow},
    ColumnType, SQLError, SQLNotice,
};

pub(super) fn missing(source: &str, target: &str) -> SQLError {
    error(
        "42704",
        format!("cast from type {source} to type {target} does not exist"),
    )
}

impl CatalogReadView {
    /// Read the selected function by OID, including a generated one-member range constructor.
    /// A function rename or schema move cannot change the selected overload.
    pub fn cast_binding(
        &self,
        source: u32,
        target: u32,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<uqa_sql::ast::FunctionBinding>>, SQLError> {
        control.check()?;
        let Some(key) = CastKey::new(source, target) else {
            return Ok(None);
        };
        let selected = self
            .snapshot()
            .definitions
            .casts
            .get(&key)
            .and_then(|row| row.conversion.function_oid())
            .map(NonZeroU32::get);
        let oid = if let Some(oid) = selected {
            oid
        } else {
            let Some(cast) = self
                .range_definition_by_oid(source)?
                .and_then(StoredRange::cast)
                .filter(|cast| cast.source == source && cast.target == target)
            else {
                return Ok(None);
            };
            cast.function
        };
        if let Some(builtin) = uqa_sql::catalog::builtin_routines::builtin_routine_identity(oid) {
            return Ok(Some(uqa_sql::catalog::casts::builtin_procedure(
                builtin, control,
            )?));
        }
        let function = self
            .sql_function_by_oid(oid)?
            .ok_or_else(|| SQLError::Internal(format!("cache lookup failed for function {oid}")))?;
        function.catalog_binding(None, control).map(Some)
    }

    pub(crate) fn cast_row(&self, key: CastKey) -> Option<CastCatalogRow> {
        self.snapshot()
            .definitions
            .casts
            .get(&key)
            .map(|row| row.catalog_row(key))
            .or_else(|| {
                builtin_casts()
                    .chain(self.ranges().filter_map(StoredRange::cast))
                    .find(|row| row.source == key.source.get() && row.target == key.target.get())
            })
    }

    pub(super) fn cast_oid_in_use(&self, oid: i64) -> bool {
        self.snapshot()
            .definitions
            .casts
            .values()
            .any(|row| i64::from(row.oid.get()) == oid)
            || self
                .ranges()
                .any(|range| range.cast_oid.map(i64::from) == Some(oid))
            || builtin_casts().any(|cast| i64::from(cast.oid) == oid)
    }
}

struct Endpoints {
    source: ResolvedTypeObject,
    target: ResolvedTypeObject,
    key: CastKey,
}

impl Endpoints {
    fn lock(ctx: &TypeSupportContext<'_>, types: &CastTarget) -> Result<Self, SQLError> {
        let source = lock_and_resolve(&ctx.types, &types.source.type_name)?;
        let target = lock_and_resolve(&ctx.types, &types.target.type_name)?;
        let key = CastKey::new(source.oid(), target.oid())
            .ok_or_else(|| SQLError::Internal("invalid cast type OID".into()))?;
        Ok(Self {
            source,
            target,
            key,
        })
    }

    fn names(&self, ctx: &TypeSupportContext<'_>) -> Result<(String, String), SQLError> {
        Ok((
            ctx.routine_types.format_type_oid(self.source.oid())?,
            ctx.routine_types.format_type_oid(self.target.oid())?,
        ))
    }

    fn require_owner(&self, ctx: &TypeSupportContext<'_>) -> Result<(), SQLError> {
        if self.source.owned_by_current_user(&ctx.types.binding)
            || self.target.owned_by_current_user(&ctx.types.binding)
        {
            return Ok(());
        }
        let (source, target) = self.names(ctx)?;
        Err(error(
            "42501",
            format!("must be owner of type {source} or type {target}"),
        ))
    }

    fn validate(&self, ctx: &TypeSupportContext<'_>, written: &CastTarget) -> Result<(), SQLError> {
        for (side, ty, name) in [
            ("source", &self.source, &written.source),
            ("target", &self.target, &written.target),
        ] {
            ty.require_defined(&name.type_name)?;
            if projection::builtin_type_is_pseudo(ty.oid()) {
                let name = ctx.routine_types.format_type_oid(ty.oid())?;
                return Err(error(
                    "42809",
                    format!("{side} data type {name} is a pseudo-type"),
                ));
            }
        }
        self.require_owner(ctx)?;
        for ty in [&self.source, &self.target] {
            crate::catalog::security::type_inquiry::require_type_oid_usage(&ctx.catalog, ty.oid())?;
        }
        for (side, ty) in [("source", &self.source), ("target", &self.target)] {
            if ty.is_domain() {
                ctx.types.notices.notice(
                    SQLNotice::warning(format!(
                        "cast will be ignored because the {side} data type is a domain"
                    ))
                    .with_sqlstate("42809"),
                );
            }
        }
        Ok(())
    }
}

impl TypeSupportContext<'_> {
    pub fn create_cast(&self, statement: &CreateCast) -> Result<(), SQLError> {
        self.types.writer.prepare_writer()?;
        let pair = Endpoints::lock(self, &statement.types)?;
        pair.validate(self, &statement.types)?;
        let key = pair.key;
        let (conversion, private) = match &statement.implementation {
            CastImplementation::Binary => {
                self.binary_cast(key)?;
                (CastConversion::Binary, false)
            }
            CastImplementation::InputOutput => (CastConversion::InputOutput, false),
            CastImplementation::Function(written) => {
                let selected = type_support::routine(
                    self,
                    written,
                    type_support::Usage::Cast,
                    |routine, catalog, oid| {
                        let control = uqa_core::memory::ProductionControl::uncontrolled();
                        super::selection_work::inline(routine.cast_conversion(
                            catalog,
                            key,
                            oid,
                            &control,
                            &mut (),
                        ))
                    },
                )?;
                (selected.selection, selected.temporary)
            }
        };
        conversion.check_distinct_types(key)?;
        let temporary = private
            || pair.source.persistence(&self.types.binding)? == RelationPersistence::Temporary
            || pair.target.persistence(&self.types.binding)? == RelationPersistence::Temporary;
        let oid =
            reserve_new_catalog_oid(self.types.identities.locks, CAST_CLASS, "cast", |oid| {
                Ok(self.catalog.catalog_read_view().cast_oid_in_use(oid))
            })?;
        if self.catalog.catalog_read_view().cast_row(key).is_some() {
            let (source, target) = pair.names(self)?;
            return Err(error(
                "42710",
                format!("cast from type {source} to type {target} already exists"),
            ));
        }
        let oid = u32::try_from(oid)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or_else(|| SQLError::Internal("invalid cast OID".into()))?;
        let row = StoredCast {
            oid,
            context: statement.context,
            conversion,
            temporary,
        };
        let mut next = self.publication.casts();
        next.insert(key, row)?;
        if !temporary {
            if let Some(catalog) = self.publication.support_catalog() {
                persistence::write(catalog, key, Some(row))?;
            }
        }
        self.publication.publish_casts(next);
        Ok(())
    }

    fn binary_cast(&self, key: CastKey) -> Result<(), SQLError> {
        let catalog = self.catalog.catalog_read_view();
        if !self
            .catalog
            .current_role()
            .role_definition(&catalog.snapshot().definitions.roles)
            .is_some_and(|role| role.has(RoleAttribute::Superuser))
        {
            return Err(error(
                "42501",
                "must be superuser to create a cast WITHOUT FUNCTION",
            ));
        }
        let resolve = |oid| {
            use uqa_sql::catalog::type_metadata::{builtin_array_element, builtin_scalar_type};
            self.routine_types
                .resolve_catalog_user_type_by_oid(oid)
                .or_else(|| builtin_scalar_type(oid).cloned())
                .or_else(|| {
                    builtin_array_element(oid).map(|elem| ColumnType::Array(Box::new(elem.clone())))
                })
                .ok_or_else(|| SQLError::Internal(format!("unknown cast type OID {oid}")))
        };
        binary_compatible(&resolve(key.source.get())?, &resolve(key.target.get())?)
    }

    pub fn drop_cast(&self, statement: &DropCast) -> Result<(), SQLError> {
        self.types.writer.prepare_writer()?;
        let pair = match Endpoints::lock(self, &statement.types) {
            Ok(pair) => pair,
            Err(SQLError::Routine { sqlstate, message })
                if statement.if_exists && matches!(sqlstate.as_str(), "42704" | "3F000") =>
            {
                self.types
                    .notices
                    .notice(SQLNotice::notice(format!("{message}, skipping")));
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let Some(row) = self.catalog.catalog_read_view().cast_row(pair.key) else {
            if statement.if_exists {
                self.types.notices.notice(SQLNotice::notice(format!(
                    "cast from type {} to type {} does not exist, skipping",
                    statement.types.source.written, statement.types.target.written
                )));
                return Ok(());
            }
            let (source, target) = pair.names(self)?;
            return Err(missing(&source, &target));
        };
        pair.require_owner(self)?;
        let address = ObjectAddress::whole(CAST_CLASS, row.oid);
        perform_deletion(
            &self.deletion.catalog_removal_context(),
            |_| Ok(vec![address]),
            statement.cascade,
        )
    }
}

pub(crate) fn remove(
    publication: &dyn TypeSupportPublication,
    key: CastKey,
) -> Result<(), SQLError> {
    let mut next = publication.casts();
    let Some(row) = next.get(&key).copied() else {
        return Ok(());
    };
    next.remove(&key)?;
    if !row.temporary {
        if let Some(catalog) = publication.support_catalog() {
            persistence::write(catalog, key, None)?;
        }
    }
    publication.publish_casts(next);
    Ok(())
}
