//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve the access method and qualified names before applying a catalog mutation.

use super::{error, oid, IndexSupport, TypeSupportContext};
use crate::catalog::{context::CatalogContext, projection::schema_object_oid, CatalogReadView};
use std::num::NonZeroU32;
use uqa_core::{memory::ProductionControl, RelationIdentity};
use uqa_sql::{
    ast::{IndexSupportKind as Kind, IndexSupportTarget},
    catalog::{
        access_methods::{self, AccessMethod, AccessMethodKind},
        index::operator_families::rows::SupportIdentity,
        temporary_namespace::is_temporary_schema_name,
    },
    SQLError,
};

impl CatalogContext<'_> {
    pub fn arbiter_class(
        &self,
        reference: uqa_sql::semantics::conflict::ArbiterReference<'_>,
    ) -> Result<uqa_sql::semantics::conflict::ArbiterClass, SQLError> {
        use uqa_sql::semantics::conflict::{ArbiterClass, ArbiterReference};
        let view = self.catalog_read_view();
        let oid = match reference {
            ArbiterReference::Named(name) => {
                Lookup::new(Kind::Class, &access_methods::BTREE, name)?
                    .resolve(self, &view)?
                    .oid
            }
            ArbiterReference::Stored(id) | ArbiterReference::Speculative(id) => id,
        };
        let support = &view.snapshot().definitions.index_support;
        let class = support
            .classes()
            .find(|row| row.identity.oid == oid)
            .map(|row| ArbiterClass {
                family: row.family,
                input: row.input,
            })
            .ok_or_else(|| SQLError::Internal(format!("missing arbiter class {oid}")))?;
        if matches!(reference, ArbiterReference::Speculative(_)) {
            class.equality_operator(support)?;
        }
        Ok(class)
    }
    pub fn bind_index_class(
        &self,
        method: AccessMethod,
        ty: &uqa_sql::ColumnType,
        selection: uqa_sql::catalog::index::operator_classes::ClassSelection<'_>,
    ) -> Result<Option<u32>, SQLError> {
        let view = self.catalog_read_view();
        let definitions = &view.snapshot().definitions;
        definitions.index_support.bind_key_class(
            method,
            ty,
            selection,
            &definitions.casts,
            |name| {
                Ok(Lookup::new(Kind::Class, &method, name)?
                    .resolve(self, &view)?
                    .oid)
            },
            |oid, _| {
                let resolution = self
                    .session
                    .relation_name_resolution_with_control(&ProductionControl::uncontrolled())?;
                index_class_name(&view, &resolution, None, oid)?
                    .ok_or_else(|| SQLError::Internal(format!("missing operator class {oid}")))
            },
        )
    }
}

pub(super) fn label(kind: Kind) -> &'static str {
    match kind {
        Kind::Class => "operator class",
        Kind::Family => "operator family",
    }
}

pub(super) struct Lookup<'a> {
    pub kind: Kind,
    pub method: &'a AccessMethod,
    pub schema: Option<String>,
    pub name: String,
}

pub(super) fn method(name: &str) -> Result<&'static AccessMethod, SQLError> {
    let selected = access_methods::ACCESS_METHODS
        .iter()
        .find(|m| m.name == name)
        .ok_or_else(|| error("42704", format!("access method \"{name}\" does not exist")))?;
    if selected.kind != AccessMethodKind::Index {
        return Err(error(
            "55000",
            format!("access method \"{name}\" is not of type INDEX"),
        ));
    }
    Ok(selected)
}

impl Lookup<'static> {
    pub(super) fn target(target: &IndexSupportTarget) -> Result<Self, SQLError> {
        Self::new(target.kind, method(&target.method)?, &target.name)
    }
}

impl<'a> Lookup<'a> {
    pub(super) fn new(kind: Kind, method: &'a AccessMethod, name: &str) -> Result<Self, SQLError> {
        let (schema, name) =
            RelationIdentity::parse_reference(name).map_err(|message| error("42601", message))?;
        Ok(Self {
            kind,
            method,
            schema,
            name,
        })
    }

    pub(super) fn duplicate(&self, schema: Option<&str>) -> SQLError {
        let location = schema.map_or_else(String::new, |name| format!(" in schema \"{name}\""));
        error(
            "42710",
            format!(
                "{} \"{}\" for access method \"{}\" already exists{location}",
                label(self.kind),
                self.name,
                self.method.name
            ),
        )
    }

    pub(super) fn missing(&self) -> SQLError {
        let name = self
            .schema
            .as_ref()
            .map_or_else(|| self.name.clone(), |s| format!("{s}.{}", self.name));
        error(
            "42704",
            format!(
                "{} \"{name}\" does not exist for access method \"{}\"",
                label(self.kind),
                self.method.name
            ),
        )
    }

    pub(super) fn in_namespace<'s>(
        &self,
        registry: &'s IndexSupport,
        namespace: i64,
    ) -> Option<SupportIdentity<'s>> {
        at(
            registry,
            self.kind,
            self.method.oid.0,
            &self.name,
            namespace,
        )
    }

    pub(super) fn resolve<'s>(
        &self,
        context: &CatalogContext<'_>,
        view: &'s CatalogReadView,
    ) -> Result<SupportIdentity<'s>, SQLError> {
        let lookup = |schema: &str| {
            self.in_namespace(
                &view.snapshot().definitions.index_support,
                schema_object_oid(view, schema),
            )
        };
        let found = if let Some(schema) = self.schema.as_deref() {
            context
                .require_namespace_usage_with_control(schema, &ProductionControl::uncontrolled())?;
            lookup(schema)
        } else {
            context
                .current_schema_names(true)?
                .iter()
                .filter(|s| !is_temporary_schema_name(s))
                .find_map(|s| lookup(s))
        };
        found.ok_or_else(|| self.missing())
    }

    pub(super) fn creation_namespace(
        &self,
        context: &TypeSupportContext<'_>,
        view: &CatalogReadView,
    ) -> Result<(NonZeroU32, bool), SQLError> {
        let schema = context
            .types
            .creation
            .object_creation_namespace(self.schema.as_deref())?;
        Ok((
            oid(schema_object_oid(view, &schema))?,
            is_temporary_schema_name(&schema),
        ))
    }
}

pub(crate) fn annotation<'s>(
    context: &CatalogContext<'_>,
    view: &'s CatalogReadView,
    target: &IndexSupportTarget,
) -> Result<(&'static str, SupportIdentity<'s>), SQLError> {
    Ok((
        label(target.kind),
        Lookup::target(target)?.resolve(context, view)?,
    ))
}

fn at<'s>(
    registry: &'s IndexSupport,
    kind: Kind,
    method: u32,
    name: &str,
    namespace: i64,
) -> Option<SupportIdentity<'s>> {
    let matches = |row: &SupportIdentity<'_>| {
        row.namespace == namespace && row.name == name && row.method == method
    };
    match kind {
        Kind::Family => registry.families().find(matches),
        Kind::Class => registry.classes().map(|row| row.identity).find(matches),
    }
}

fn by_oid(registry: &IndexSupport, kind: Kind, id: u32) -> Option<SupportIdentity<'_>> {
    match kind {
        Kind::Family => registry.families().find(|row| row.oid == id),
        Kind::Class => registry
            .classes()
            .map(|row| row.identity)
            .find(|row| row.oid == id),
    }
}

fn in_path(
    context: &CatalogContext<'_>,
    view: &CatalogReadView,
    kind: Kind,
    row: SupportIdentity<'_>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let resolution = context
        .session
        .relation_name_resolution_with_control(control)?;
    visible_with_resolution(view, &resolution, kind, row, control)
}

fn visible_with_resolution(
    view: &CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    kind: Kind,
    row: SupportIdentity<'_>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let schemas = crate::catalog::namespaces::current_schema_names_with_control(
        view,
        resolution,
        &resolution.current_user,
        true,
        control,
    )?;
    let registry = &view.snapshot().definitions.index_support;
    for schema in schemas
        .iter()
        .filter(|name| !is_temporary_schema_name(name))
    {
        control.check()?;
        if let Some(first) = at(
            registry,
            kind,
            row.method,
            row.name,
            schema_object_oid(view, schema),
        ) {
            return Ok(first.oid == row.oid);
        }
    }
    Ok(false)
}

/// The class is fixed by identity. Only the spelling is affected by visibility.
pub(crate) fn index_class_name(
    view: &CatalogReadView,
    resolution: &crate::catalog::RelationNameResolution,
    ty: Option<&uqa_sql::ColumnType>,
    id: u32,
) -> Result<Option<String>, SQLError> {
    use uqa_sql::expr::quote_ident;
    let row = view
        .snapshot()
        .definitions
        .index_support
        .classes()
        .find(|row| row.identity.oid == id)
        .ok_or_else(|| SQLError::Internal(format!("missing operator class {id}")))?;
    let class = row.identity;
    if let Some(ty) = ty.filter(|_| row.default) {
        let method = uqa_sql::catalog::access_methods::AccessMethodOID(class.method)
            .resolve()
            .ok_or_else(|| SQLError::Internal("missing index access method".into()))?;
        let definitions = &view.snapshot().definitions;
        if definitions
            .index_support
            .is_default_key_class(*method, ty, id, &definitions.casts)?
        {
            return Ok(None);
        }
    }
    let name = quote_ident(class.name);
    if visible_with_resolution(
        view,
        resolution,
        Kind::Class,
        class,
        &ProductionControl::uncontrolled(),
    )? {
        Ok(Some(name))
    } else {
        let schema = crate::catalog::namespaces::schema_name(view, oid(class.namespace)?)?;
        Ok(Some(format!("{}.{name}", quote_ident(&schema))))
    }
}

pub(crate) fn visible(
    context: &CatalogContext<'_>,
    kind: Kind,
    arguments: &[uqa_core::Value],
    control: &ProductionControl<'_>,
) -> Result<uqa_core::Value, SQLError> {
    use uqa_core::Value;
    let id = match arguments {
        [Value::Int(id)] => u32::try_from(*id).ok(),
        [Value::Null] => None,
        _ => {
            return Err(SQLError::TypeMismatch(format!(
                "expected an {} OID",
                label(kind)
            )))
        }
    };
    let view = context.catalog_read_view();
    let Some(row) =
        id.and_then(|oid| by_oid(&view.snapshot().definitions.index_support, kind, oid))
    else {
        return Ok(Value::Null);
    };
    in_path(context, &view, kind, row, control).map(Value::Bool)
}

pub(crate) fn description(
    context: &CatalogContext<'_>,
    view: &CatalogReadView,
    kind: Kind,
    id: u32,
) -> Result<Option<String>, SQLError> {
    let Some(row) = by_oid(&view.snapshot().definitions.index_support, kind, id) else {
        return Ok(None);
    };
    let method = uqa_sql::catalog::access_methods::AccessMethodOID(row.method)
        .resolve()
        .ok_or_else(|| SQLError::Internal("missing access method".into()))?;
    let name = if in_path(context, view, kind, row, &ProductionControl::uncontrolled())? {
        row.name.to_owned()
    } else {
        let schema = crate::catalog::namespaces::schema_name(view, oid(row.namespace)?)?;
        format!("{schema}.{}", row.name)
    };
    Ok(Some(format!(
        "{} {name} for access method {}",
        label(kind),
        method.name
    )))
}
