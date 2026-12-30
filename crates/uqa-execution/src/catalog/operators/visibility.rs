//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Operator signatures use the same namespace and shadowing rules in DDL, OID input, visibility queries and SQL output.

use super::{projection, CatalogContext, CatalogReadView, OperatorRow, VirtualRelation, OPERATORS};
use uqa_core::{memory::ProductionControl, Value};
use uqa_sql::{
    catalog::{operators::declared::Operators, temporary_namespace::is_temporary_schema_name},
    SQLError,
};

#[derive(Clone, Copy)]
pub(crate) struct OperatorRows<'a> {
    pub(crate) local: &'a Operators,
    pub(crate) bootstrap: i64,
}

pub(crate) enum Selection {
    Missing,
    Unique(u32),
    Ambiguous,
}

impl<'a> OperatorRows<'a> {
    pub(super) fn declarations(
        self,
    ) -> impl Iterator<Item = &'a uqa_sql::catalog::operators::declared::StoredOperator> {
        self.local
            .values()
            .chain(uqa_sql::catalog::builtin_routines::AGEOperator::operators().iter())
    }

    pub(crate) fn rows(self) -> impl Iterator<Item = OperatorRow<'a>> {
        OPERATORS
            .iter()
            .map(move |row| OperatorRow::builtin(row, self.bootstrap))
            .chain(self.declarations().map(OperatorRow::from))
    }

    pub(crate) fn get(self, oid: u32) -> Option<OperatorRow<'a>> {
        if let Some(row) = self.local.get(&oid).or_else(|| {
            uqa_sql::catalog::builtin_routines::AGEOperator::operators()
                .iter()
                .find(|row| row.oid.get() == oid)
        }) {
            return Some(row.into());
        }
        let row = uqa_sql::catalog::operators::builtin_operator(oid)?;
        Some(OperatorRow::builtin(row, self.bootstrap))
    }

    pub(crate) fn signature(
        self,
        namespace: i64,
        name: &str,
        operands: [u32; 2],
    ) -> Option<OperatorRow<'a>> {
        self.rows().find(|row| {
            row.namespace == namespace && row.name == name && [row.left, row.right] == operands
        })
    }

    /// An earlier namespace hides the same signature. A second *different*
    /// signature makes name-only input ambiguous, even in the same schema.
    pub(crate) fn select(
        self,
        namespaces: impl Iterator<Item = i64>,
        name: &str,
        operands: Option<[u32; 2]>,
        control: &ProductionControl<'_>,
    ) -> Result<Selection, SQLError> {
        let mut first = None;
        for namespace in namespaces {
            control.check()?;
            for row in self.rows() {
                control.check()?;
                if row.namespace != namespace || row.name != name {
                    continue;
                }
                let signature = [row.left, row.right];
                if let Some(expected) = operands {
                    if expected == signature {
                        return Ok(Selection::Unique(row.oid));
                    }
                } else if let Some((_, previous)) = first {
                    if signature != previous {
                        return Ok(Selection::Ambiguous);
                    }
                } else {
                    first = Some((row.oid, signature));
                }
            }
        }
        Ok(first.map_or(Selection::Missing, |(oid, _)| Selection::Unique(oid)))
    }

    pub(crate) fn visible(
        self,
        row: OperatorRow<'_>,
        path: &[String],
        namespace: impl Fn(&str) -> Option<i64>,
        exact: bool,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        let schemas = path
            .iter()
            .filter(|schema| !is_temporary_schema_name(schema))
            .filter_map(|schema| namespace(schema));
        let operands = exact.then_some([row.left, row.right]);
        Ok(
            matches!(self.select(schemas,row.name,operands,control)?,Selection::Unique(oid) if oid==row.oid),
        )
    }
}

impl CatalogReadView {
    pub(crate) fn operator_catalog(&self) -> OperatorRows<'_> {
        OperatorRows {
            local: &self.snapshot().definitions.operators,
            bootstrap: projection::schema_object_oid(self, VirtualRelation::PgOperator.namespace()),
        }
    }
}

pub(crate) fn operator_is_visible(
    context: &CatalogContext<'_>,
    arguments: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Value, SQLError> {
    let [Value::Int(oid)] = arguments else {
        if matches!(arguments, [Value::Null]) {
            return Ok(Value::Null);
        }
        return Err(SQLError::TypeMismatch("expected an operator OID".into()));
    };
    let view = context.catalog_read_view();
    let Some(row) = u32::try_from(*oid)
        .ok()
        .and_then(|oid| view.operator_by_oid(oid))
    else {
        return Ok(Value::Null);
    };
    let resolution = context
        .session
        .relation_name_resolution_with_control(control)?;
    let schemas = crate::catalog::namespaces::current_schema_names_with_control(
        &view,
        &resolution,
        &resolution.current_user,
        true,
        control,
    )?;
    view.operator_catalog()
        .visible(
            row,
            &schemas,
            |schema| Some(projection::schema_object_oid(&view, schema)),
            true,
            control,
        )
        .map(Value::Bool)
}
