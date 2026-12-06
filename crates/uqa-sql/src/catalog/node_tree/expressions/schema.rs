//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed catalog attributes used by stored expression encoding.

use crate::schema::{ColumnTypeSchema, ScalarTypeSchema};
use crate::{ColumnType, RowSchema, SQLError};

/// A resolved attribute in the same generation as the expression's type lookup. Attribute numbers are catalog identities, not positions after projection or a dropped column.
pub struct ColumnReference<'a> {
    pub attribute_number: i64,
    pub ty: &'a ColumnType,
    pub collation_oid: i64,
}

/// A physical column together with the query-level address of its range table entry.
pub struct VariableReference<'a> {
    pub column: ColumnReference<'a>,
    pub range: i64,
    pub levels_up: i64,
    /// Range and attribute written in SQL when a join alias hides the underlying source.
    pub syntactic: Option<(i64, i64)>,
    /// Outer joins whose unmatched side can supply NULL for this reference.
    pub nulling_relations: &'a [i64],
}

/// A range reference can select one variable or the fields exposed by a column-list alias.
pub enum ExpressionReference<'a> {
    Variable(VariableReference<'a>),
    Row(Vec<(&'a str, VariableReference<'a>)>),
}

impl ExpressionReference<'_> {
    pub(super) fn into_nested_scope(mut self) -> Self {
        match &mut self {
            Self::Variable(reference) => reference.levels_up += 1,
            Self::Row(columns) => {
                for (_, reference) in columns {
                    reference.levels_up += 1;
                }
            }
        }
        self
    }
}

/// Stored expression encoding needs the original attribute identity and collation as well as its type. Borrow declarations directly when those identities are available; an execution-only schema retains its existing positional contract.
pub trait ExpressionSchema: ScalarTypeSchema {
    fn query_depth(&self) -> usize {
        0
    }

    fn record_aggregate(&self, _owner: usize) {}

    fn column_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
    ) -> Result<ColumnReference<'_>, SQLError>;

    fn expression_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
        whole_row: bool,
    ) -> Result<ExpressionReference<'_>, SQLError> {
        let column = if whole_row
            || (qualifier.is_none()
                && !self.has_unqualified_column(name)
                && self.whole_row_type(name).is_some())
        {
            self.whole_row_reference(name)?
        } else {
            self.column_reference(name, qualifier)?
        };
        Ok(ExpressionReference::Variable(VariableReference {
            column,
            range: 1,
            levels_up: 0,
            syntactic: None,
            nulling_relations: &[],
        }))
    }

    fn variable_relation_oid(&self, range: i64, attribute: i64, levels_up: i64) -> Option<u32> {
        (range == 1 && levels_up == 0)
            .then(|| self.attribute_relation_oid(attribute))
            .flatten()
    }

    /// Origin of a selected ordinary or system attribute, when its physical relation is known.
    fn attribute_relation_oid(&self, _attribute: i64) -> Option<u32> {
        None
    }

    /// Whole-row Vars retain attribute zero and the relation's actual named type, independently of its current live attribute list.
    fn whole_row_reference(&self, qualifier: &str) -> Result<ColumnReference<'_>, SQLError> {
        self.whole_row_type(qualifier)
            .map(|ty| ColumnReference {
                attribute_number: 0,
                ty,
                collation_oid: 0,
            })
            .ok_or_else(|| SQLError::UnknownTable(qualifier.into()))
    }
}

impl ExpressionSchema for RowSchema {
    fn attribute_relation_oid(&self, attribute: i64) -> Option<u32> {
        let position = usize::try_from(attribute).ok()?.checked_sub(1)?;
        let qualifier = self.identity(position)?.qualifier()?;
        let ColumnType::Composite(row) = self.whole_row_type(qualifier)? else {
            return None;
        };
        Some(row.relation_oid)
    }

    fn column_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
    ) -> Result<ColumnReference<'_>, SQLError> {
        let position = qualifier
            .map_or_else(
                || self.unqualified_position(name),
                |qualifier| self.qualified_position(qualifier, name),
            )
            .ok_or_else(|| SQLError::UnknownColumn(name.into()))?;
        let ty = self
            .column_type(position)
            .ok_or_else(|| SQLError::Internal("catalog column has no declared type".into()))?;
        Ok(ColumnReference {
            attribute_number: i64::try_from(position + 1)
                .map_err(|_| SQLError::Internal("column ordinal overflow".into()))?,
            ty,
            collation_oid: i64::from(
                self.column_collation(position)
                    .expect("typed catalog column collation"),
            ),
        })
    }
}

impl ExpressionSchema for ColumnTypeSchema<'_> {
    fn attribute_relation_oid(&self, _attribute: i64) -> Option<u32> {
        self.relation_oid()
    }

    fn column_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
    ) -> Result<ColumnReference<'_>, SQLError> {
        if qualifier.is_some_and(|qualifier| !self.has_qualifier(qualifier)) {
            return Err(SQLError::UnknownColumn(name.into()));
        }
        let mut matching = self
            .columns()
            .iter()
            .enumerate()
            .filter(|(_, column)| column.name == name);
        let Some((position, column)) = matching.next() else {
            if let Some(attribute) = self.system_attribute(name) {
                return Ok(ColumnReference {
                    attribute_number: i64::from(attribute as i16),
                    ty: attribute.column_type(),
                    collation_oid: crate::catalog::type_metadata::pg_type_collation_oid(
                        attribute.column_type(),
                    ),
                });
            }
            if qualifier.is_none() && self.has_qualifier(name) {
                return self.whole_row_reference(name);
            }
            return Err(SQLError::UnknownColumn(name.into()));
        };
        if matching.next().is_some() {
            return Err(SQLError::UnknownColumn(name.into()));
        }
        let attribute_number = column.attribute_number.map_or_else(
            || {
                i64::try_from(position + 1)
                    .map_err(|_| SQLError::Internal("column ordinal overflow".into()))
            },
            |number| Ok(i64::from(number)),
        )?;
        if attribute_number <= 0 {
            return Err(SQLError::Internal(
                "invalid catalog attribute number".into(),
            ));
        }
        Ok(ColumnReference {
            attribute_number,
            ty: &column.ty,
            collation_oid: crate::catalog::collations::declarations::column_oid(column),
        })
    }
}
