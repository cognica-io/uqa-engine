//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Store the same explicit field selections that were bound at definition
//! time. The original spelling and position of each base survive expansion.

use super::{Actions, BTreeSet, Expr, Reader, SQLError, Statement, Work};
use crate::ast::Projection;
use uqa_core::memory::ProductionControl;

/// A bound range supplies its ordered columns, even when several share a name.
/// Other composite values need individual selections of the original attributes.
pub(crate) enum StoredFields {
    Range,
    Attributes(Vec<String>),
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
    fn expanded_fields(&mut self, item: &mut Expr) -> Result<Option<Vec<String>>, SQLError> {
        let Some(base) = item.expansion_base() else {
            return Ok(None);
        };
        match self
            .0
            .next()
            .ok_or_else(|| SQLError::Internal("unbound stored field selection".into()))?
        {
            StoredFields::Range => {
                let (Expr::Column(name) | Expr::QualifiedStar(name)) = base else {
                    return Err(SQLError::Internal(
                        "bound range lost its column reference".into(),
                    ));
                };
                *item = Expr::QualifiedStar(name.clone());
                Ok(None)
            }
            StoredFields::Attributes(names) => Ok(Some(names)),
        }
    }
}

pub(super) trait Item: Send {
    fn expression<W>(&mut self, actions: &mut impl Actions<W>) -> Result<&mut Expr, SQLError>;
    fn field(&self, name: String) -> Self;
}

impl Item for Expr {
    fn expression<W>(&mut self, _: &mut impl Actions<W>) -> Result<&mut Expr, SQLError> {
        Ok(self)
    }
    fn field(&self, name: String) -> Self {
        let mut item = self.clone();
        let Self::Func { args, .. } = &mut item else {
            unreachable!("selected field syntax")
        };
        args[1] = Self::Literal(uqa_core::Value::Str(name));
        item
    }
}

impl Item for Projection {
    fn expression<W>(&mut self, actions: &mut impl Actions<W>) -> Result<&mut Expr, SQLError> {
        actions.projection(self)?;
        Ok(&mut self.expr)
    }
    fn field(&self, name: String) -> Self {
        Self {
            expr: self.expr.field(name.clone()),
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
        let mut selected = Vec::new();
        for (position, item) in items.iter_mut().enumerate() {
            let expression = item.expression(self.actions)?;
            if let Some(names) = self.actions.expanded_fields(expression)? {
                selected.push((position, names));
            }
            self.bind_expr(expression, ctes).await?;
        }
        if !selected.is_empty() {
            // Expand after descent. A nested selection contributes one syntax
            // site even if its containing expression is copied several times.
            let mut fields = selected.into_iter().peekable();
            for (position, item) in std::mem::take(items).into_iter().enumerate() {
                if let Some((_, names)) = fields.next_if(|(index, _)| *index == position) {
                    items.extend(names.into_iter().map(|name| item.field(name)));
                } else {
                    items.push(item);
                }
            }
        }
        Ok(())
    }
}
