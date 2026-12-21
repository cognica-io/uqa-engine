//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store the same explicit field selections that were bound at definition
//! time. The original spelling and position of each base survive expansion.

use super::{Actions, BTreeSet, Expr, Reader, SQLError, Statement, Work};
use crate::ast::{CompositeFieldBinding, Projection};
use uqa_core::memory::ProductionControl;

/// A bound range supplies its ordered columns, even when several share a name.
/// Other composite values need individual selections of the original attributes.
pub(crate) enum StoredFields {
    Range,
    Attributes(Vec<(String, Option<CompositeFieldBinding>)>),
    Columns(Vec<Expr>),
}

pub(crate) fn expand_fields(
    statement: &mut Statement,
    fields: Vec<StoredFields>,
) -> Result<(), SQLError> {
    let mut selections = Selections(fields.into_iter());
    let control = ProductionControl::uncontrolled();
    let mut work = ();
    let mut reader = Reader::new(&mut selections, &control, &mut work);
    crate::catalog::work::inline(reader.bind_statement(statement))?;
    if selections.0.next().is_some() {
        return Err(SQLError::Internal(
            "unmatched stored field selection".into(),
        ));
    }
    Ok(())
}

struct Selections(std::vec::IntoIter<StoredFields>);

impl Actions<()> for Selections {
    fn expanded_fields(
        &mut self,
        item: &mut Expr,
        row: bool,
    ) -> Result<Option<StoredFields>, SQLError> {
        if item.expansion_base().is_none() && !(row && matches!(item, Expr::QualifiedStar(_))) {
            return Ok(None);
        }
        let fields = self
            .0
            .next()
            .ok_or_else(|| SQLError::Internal("unbound stored field selection".into()))?;
        if matches!(fields, StoredFields::Range) {
            let Some(Expr::Column(name) | Expr::QualifiedStar(name)) = item.expansion_base() else {
                return Err(SQLError::Internal(
                    "bound range lost its column reference".into(),
                ));
            };
            *item = Expr::QualifiedStar(name.clone());
            return Ok(None);
        }
        Ok(Some(fields))
    }
}

pub(super) trait Item: Send {
    fn expression<W>(&mut self, actions: &mut impl Actions<W>) -> Result<&mut Expr, SQLError>;
    fn field(&self, name: String, field: Option<CompositeFieldBinding>) -> Self;
    fn column(expr: Expr) -> Self;
}

impl Item for Expr {
    fn expression<W>(&mut self, _: &mut impl Actions<W>) -> Result<&mut Expr, SQLError> {
        Ok(self)
    }
    fn column(expr: Expr) -> Self {
        expr
    }
    fn field(&self, name: String, field: Option<CompositeFieldBinding>) -> Self {
        let mut item = self.clone();
        let Self::Func {
            args,
            binding: Some(binding),
            ..
        } = &mut item
        else {
            unreachable!("selected field syntax")
        };
        if let Some(field) = field {
            binding.set_composite_field(field);
        }
        args[1] = Self::Literal(uqa_core::Value::Str(name));
        item
    }
}

impl Item for Projection {
    fn expression<W>(&mut self, actions: &mut impl Actions<W>) -> Result<&mut Expr, SQLError> {
        actions.projection(self)?;
        Ok(&mut self.expr)
    }
    fn column(expr: Expr) -> Self {
        Self { expr, alias: None }
    }
    fn field(&self, name: String, field: Option<CompositeFieldBinding>) -> Self {
        Self {
            expr: self.expr.field(name.clone(), field),
            alias: Some(name),
        }
    }
}

impl<W: Work + Send, A: Actions<W>> Reader<'_, '_, A, W> {
    pub(super) async fn bind_items<T: Item>(
        &mut self,
        items: &mut Vec<T>,
        ctes: &BTreeSet<String>,
    ) -> Result<(), SQLError> {
        self.bind_list(items, ctes, false).await
    }

    pub(super) async fn bind_list<T: Item>(
        &mut self,
        items: &mut Vec<T>,
        ctes: &BTreeSet<String>,
        row: bool,
    ) -> Result<(), SQLError> {
        let mut selected = Vec::new();
        for (position, item) in items.iter_mut().enumerate() {
            let expression = item.expression(self.actions)?;
            if let Some(selection) = self.actions.expanded_fields(expression, row)? {
                selected.push((position, selection));
            }
            self.bind_expr(expression, ctes).await?;
        }
        if !selected.is_empty() {
            // Expand after descent. A nested selection contributes one syntax
            // site even if its containing expression is copied several times.
            let mut fields = selected.into_iter().peekable();
            for (position, item) in std::mem::take(items).into_iter().enumerate() {
                match fields
                    .next_if(|(index, _)| *index == position)
                    .map(|(_, choice)| choice)
                {
                    Some(StoredFields::Attributes(names)) => items.extend(
                        names
                            .into_iter()
                            .map(|(name, field)| item.field(name, field)),
                    ),
                    Some(StoredFields::Columns(columns)) => {
                        items.extend(columns.into_iter().map(T::column));
                    }
                    Some(StoredFields::Range) | None => items.push(item),
                }
            }
        }
        Ok(())
    }
}
