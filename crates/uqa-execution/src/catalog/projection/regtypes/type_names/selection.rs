//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One borrowed type selection feeds complete descriptors and stable routine identities.

use crate::catalog::{
    composite_type::relations::{self, NamedRelationType},
    selection_work::{checkpoint, equal, Work},
    CatalogReadView,
};
use uqa_core::{
    image_io::AsyncImageInput,
    memory::{Produced, ProductionControl},
};
use uqa_sql::{
    ast::{UserTypeIdentity, UserTypeKind},
    catalog::{
        composite_type::StoredComposite, domain::StoredDomain, enum_type::StoredEnum,
        range_type::StoredRange,
    },
    ColumnType, SQLError,
};

pub(super) enum Definition<'a> {
    Range(&'a StoredRange, bool),
    Domain(&'a StoredDomain),
    Base(&'a uqa_sql::catalog::shell_type::StoredShellType),
    Enum(&'a StoredEnum),
    Composite(&'a StoredComposite),
    Relation(NamedRelationType<'a>),
}
pub(super) struct Selected<'a> {
    definition: Definition<'a>,
    array: bool,
}
impl Selected<'_> {
    pub(super) fn project(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        let ty = match &self.definition {
            Definition::Range(value, true) => value.multirange_type_with_control(control)?,
            Definition::Range(value, false) => value.column_type_with_control(control)?,
            Definition::Domain(value) => value.column_type_with_control(control)?,
            Definition::Base(value) => value.column_type_with_control(control)?,
            Definition::Enum(value) => value.column_type_with_control(control)?,
            Definition::Composite(value) => value.column_type_with_control(control)?,
            Definition::Relation(value) => return value.project(control),
        };
        super::production::array_type(ty, self.array, control).map(Some)
    }
    fn identity(&self) -> Option<UserTypeIdentity> {
        let (kind, oid, array) = match &self.definition {
            Definition::Range(value, true) => {
                (UserTypeKind::Multirange, value.multirange.oid, self.array)
            }
            Definition::Range(value, false) => (UserTypeKind::Range, value.oid, self.array),
            Definition::Domain(value) => (UserTypeKind::Domain, value.oid, self.array),
            Definition::Base(value) => (UserTypeKind::Base, value.oid, self.array),
            Definition::Enum(value) => (UserTypeKind::Enum, value.oid, self.array),
            Definition::Composite(value) => (UserTypeKind::Composite, value.oid, self.array),
            Definition::Relation(value) => {
                (UserTypeKind::Composite, value.oids.row_type?, value.array)
            }
        };
        Some(UserTypeIdentity {
            kind,
            oid,
            dimensions: usize::from(array),
        })
    }
}

/// Select only the identity of a qualified native user type. No domain base type, descriptor or relation columns are copied.
pub async fn catalog_user_type_name_identity_from_input(
    catalog: &CatalogReadView,
    schema: &str,
    name: &str,
    control: &ProductionControl<'_>,
    input: &mut AsyncImageInput<'_>,
) -> Result<Option<UserTypeIdentity>, SQLError> {
    control.check()?;
    let selected = select(catalog, schema, name, control, input)
        .await?
        .and_then(|value| value.identity());
    control.check()?;
    Ok(selected)
}

pub(super) async fn select<'a>(
    catalog: &'a CatalogReadView,
    schema: &str,
    name: &str,
    control: &ProductionControl<'_>,
    work: &mut impl Work,
) -> Result<Option<Selected<'a>>, SQLError> {
    for definition in catalog.ranges() {
        checkpoint(control, work).await?;
        for (identity, array, multi) in [
            (&definition.identity, &definition.array_name, false),
            (
                &definition.multirange.identity,
                &definition.multirange.array_name,
                true,
            ),
        ] {
            if !equal(&identity.schema, schema, control, work).await? {
                continue;
            }
            let base = equal(&identity.name, name, control, work).await?;
            let array = equal(array, name, control, work).await?;
            if base || array {
                return Ok(Some(Selected {
                    definition: Definition::Range(definition, multi),
                    array,
                }));
            }
        }
    }
    let domains = catalog.domains().map(|ty| {
        Some((
            &ty.identity,
            ty.array_name.as_deref(),
            Definition::Domain(ty),
        ))
    });
    if let Some(selected) = named(domains, schema, name, control, work).await? {
        return Ok(Some(selected));
    }
    let bases = catalog.shells().map(|ty| {
        ty.definition.as_ref().map(|base| {
            (
                &ty.identity,
                Some(base.array_name.as_str()),
                Definition::Base(ty),
            )
        })
    });
    if let Some(selected) = named(bases, schema, name, control, work).await? {
        return Ok(Some(selected));
    }
    let enums = catalog.enums().map(|ty| {
        Some((
            &ty.identity,
            Some(ty.array_name.as_str()),
            Definition::Enum(ty),
        ))
    });
    if let Some(selected) = named(enums, schema, name, control, work).await? {
        return Ok(Some(selected));
    }
    let composites = catalog.composites().map(|ty| {
        Some((
            &ty.identity,
            Some(ty.array_name.as_str()),
            Definition::Composite(ty),
        ))
    });
    if let Some(selected) = named(composites, schema, name, control, work).await? {
        return Ok(Some(selected));
    }
    Ok(
        relations::select_name_from(catalog, schema, name, control, work)
            .await?
            .map(|value| Selected {
                definition: Definition::Relation(value),
                array: false,
            }),
    )
}

type Named<'a> = (
    &'a uqa_core::RelationIdentity,
    Option<&'a str>,
    Definition<'a>,
);

/// A shell still counts as a visited definition. Only completed declarations
/// supply scalar and array identities.
async fn named<'a>(
    candidates: impl Iterator<Item = Option<Named<'a>>>,
    schema: &str,
    name: &str,
    control: &ProductionControl<'_>,
    work: &mut impl Work,
) -> Result<Option<Selected<'a>>, SQLError> {
    for entry in candidates {
        checkpoint(control, work).await?;
        let Some((identity, array_name, definition)) = entry else {
            continue;
        };
        if !equal(&identity.schema, schema, control, work).await? {
            continue;
        }
        let base = equal(&identity.name, name, control, work).await?;
        let array = match array_name {
            Some(array) => equal(array, name, control, work).await?,
            None => uqa_sql::catalog::array_type_names::default_array_type_name_matches(
                &identity.name,
                name,
            ),
        };
        if base || array {
            return Ok(Some(Selected {
                definition,
                array: !base,
            }));
        }
    }
    Ok(None)
}
