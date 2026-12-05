//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve visible names to physical Vars while retaining the spelling selected at each join boundary.

use super::super::schema::VariableReference;
use super::super::{ColumnReference, Encoder, ExpressionReference, ExpressionSchema, TypedNode};
use super::{ordinal, Address, Origin, Qualifier, RangeScope};
use crate::ast::InternalColumnRef;
use crate::schema::ScalarTypeSchema;
use crate::{ColumnType, RowSchema, SQLError};

impl RangeScope<'_> {
    fn qualifier(&self, name: &str) -> Option<&Qualifier> {
        self.qualifiers.iter().find(|entry| entry.name == name)
    }

    fn qualified_position(&self, qualifier: &Qualifier, name: &str) -> Option<usize> {
        let range = &self.ranges[qualifier.range];
        match qualifier.using_columns {
            Some(width) => {
                (0..width).find(|&position| range.public.public_name(position) == Some(name))
            }
            None => range.lookup.unqualified_position(name),
        }
    }

    fn ambiguous_attribute(&self, qualifier: &Qualifier, name: &str) -> bool {
        qualifier.using_columns.is_none()
            && self.ranges[qualifier.range]
                .lookup
                .column_is_ambiguous(name)
    }

    fn note_read(&self, address: Address) {
        match &self.ranges[address.range].origin {
            Origin::Relation { selected, .. } => {
                selected.borrow_mut().insert(address.number);
            }
            Origin::Join { children } if address.number == 0 => {
                for &child in children {
                    self.note_read(Address::new(child, 0));
                }
            }
            Origin::Join { .. } => {}
        }
    }

    fn variable_at<'a>(
        &'a self,
        address: Address,
        ty: &'a ColumnType,
        collation_oid: i64,
    ) -> Result<VariableReference<'a>, SQLError> {
        Ok(VariableReference {
            column: ColumnReference {
                attribute_number: address.number,
                ty,
                collation_oid,
            },
            range: ordinal(address.range)?,
            levels_up: 0,
            syntactic: address.syntax,
            nulling_relations: &self.ranges[address.range].nulling,
        })
    }

    pub(super) fn input_var(
        &self,
        index: usize,
        position: usize,
        select: bool,
    ) -> Result<TypedNode, SQLError> {
        Ok(Encoder::variable(
            self.input_reference(index, position, select)?,
        ))
    }

    fn input_reference(
        &self,
        index: usize,
        position: usize,
        select: bool,
    ) -> Result<VariableReference<'_>, SQLError> {
        let range = &self.ranges[index];
        let address = range.addresses[position];
        if select {
            self.note_read(address);
        }
        let ty = range
            .public
            .column_type(position)
            .ok_or_else(|| crate::catalog::node_tree::invalid("join input has no declared type"))?;
        let collation = i64::from(range.public.column_collation(position).unwrap_or(0));
        self.variable_at(address, ty, collation)
    }

    fn range_row(&self, qualifier: &Qualifier) -> Result<ExpressionReference<'_>, SQLError> {
        let range = &self.ranges[qualifier.range];
        if let Some(width) = qualifier.using_columns {
            let columns = (0..width)
                .map(|pos| {
                    let name = range
                        .public
                        .public_name(pos)
                        .unwrap_or(&range.public.columns()[pos]);
                    Ok((name, self.input_reference(qualifier.range, pos, true)?))
                })
                .collect::<Result<_, SQLError>>()?;
            return Ok(ExpressionReference::Row(columns));
        }
        let address = Address::new(qualifier.range, 0);
        self.note_read(address);
        self.variable_at(address, &range.row_type, 0)
            .map(ExpressionReference::Variable)
    }

    fn column_scope(&self, name: &str) -> &dyn ScalarTypeSchema {
        if self.local.has_unqualified_column(name) {
            &self.local
        } else {
            self.parent
        }
    }
}

impl ScalarTypeSchema for RangeScope<'_> {
    fn has_unqualified_column(&self, name: &str) -> bool {
        self.column_scope(name).has_unqualified_column(name)
    }
    fn column_is_ambiguous(&self, name: &str) -> bool {
        self.column_scope(name).column_is_ambiguous(name)
    }
    fn type_of(&self, name: &str) -> Option<&ColumnType> {
        self.column_scope(name).type_of(name)
    }
    fn collation_of(&self, name: &str) -> Option<u32> {
        self.column_scope(name).collation_of(name)
    }
    fn column_type(&self, pos: usize) -> Option<&ColumnType> {
        self.local.column_type(pos)
    }
    fn column_collation(&self, pos: usize) -> Option<u32> {
        self.local.column_collation(pos)
    }
    fn internal_type(&self, key: InternalColumnRef) -> Option<&ColumnType> {
        self.local.internal_type(key)
    }
    fn has_qualifier(&self, name: &str) -> bool {
        self.qualifier(name).is_some() || self.parent.has_qualifier(name)
    }
    fn whole_row_type(&self, name: &str) -> Option<&ColumnType> {
        match self.qualifier(name) {
            Some(item) => Some(&self.ranges[item.range].row_type),
            None => self.parent.whole_row_type(name),
        }
    }
    fn has_qualified_column(&self, q: &str, name: &str) -> bool {
        self.qualifier(q).map_or_else(
            || self.parent.has_qualified_column(q, name),
            |item| {
                self.qualified_position(item, name).is_some()
                    || self.ambiguous_attribute(item, name)
            },
        )
    }
    fn qualified_column_is_ambiguous(&self, q: &str, name: &str) -> bool {
        self.qualifier(q).map_or_else(
            || self.parent.qualified_column_is_ambiguous(q, name),
            |item| self.ambiguous_attribute(item, name),
        )
    }
    fn qualified_type(&self, q: &str, name: &str) -> Option<&ColumnType> {
        match self.qualifier(q) {
            Some(item) => self.ranges[item.range]
                .lookup
                .column_type(self.qualified_position(item, name)?),
            None => self.parent.qualified_type(q, name),
        }
    }
    fn qualified_collation(&self, q: &str, name: &str) -> Option<u32> {
        match self.qualifier(q) {
            Some(item) => self.ranges[item.range]
                .lookup
                .column_collation(self.qualified_position(item, name)?),
            None => self.parent.qualified_collation(q, name),
        }
    }
    fn columns_are_open(&self, q: Option<&str>) -> bool {
        match q.and_then(|q| self.qualifier(q)) {
            Some(_) => false,
            None => self.parent.columns_are_open(q),
        }
    }
    fn physical_schema(&self) -> Option<&RowSchema> {
        None
    }
}

impl ExpressionSchema for RangeScope<'_> {
    fn query_depth(&self) -> usize {
        self.parent.query_depth() + 1
    }
    fn record_aggregate(&self, owner: usize) {
        if owner == self.query_depth() {
            self.has_aggregates.set(true);
        } else {
            self.parent.record_aggregate(owner);
        }
    }
    fn variable_relation_oid(&self, range: i64, number: i64, levels: i64) -> Option<u32> {
        if levels > 0 {
            return self.parent.variable_relation_oid(range, number, levels - 1);
        }
        let row = self
            .ranges
            .get(usize::try_from(range).ok()?.checked_sub(1)?)?;
        match row.origin {
            Origin::Relation { oid, .. } => Some(oid),
            Origin::Join { .. } => None,
        }
    }
    fn column_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
    ) -> Result<ColumnReference<'_>, SQLError> {
        match self.expression_reference(name, qualifier, false)? {
            ExpressionReference::Variable(reference) => Ok(reference.column),
            ExpressionReference::Row(_) => Err(SQLError::UnknownColumn(name.into())),
        }
    }
    fn expression_reference(
        &self,
        name: &str,
        qualifier: Option<&str>,
        whole_row: bool,
    ) -> Result<ExpressionReference<'_>, SQLError> {
        let whole = whole_row
            || (qualifier.is_none()
                && !self.has_unqualified_column(name)
                && self.has_qualifier(name));
        let named = if whole { Some(name) } else { qualifier };
        let outer = || {
            self.parent
                .expression_reference(name, qualifier, whole)
                .map(ExpressionReference::into_nested_scope)
        };
        let (address, schema, pos) = if let Some(q) = named {
            let Some(item) = self.qualifier(q) else {
                return outer();
            };
            let range = &self.ranges[item.range];
            if whole {
                return self.range_row(item);
            }
            if self.ambiguous_attribute(item, name) {
                return Err(SQLError::AmbiguousColumn(name.into()));
            }
            let pos = self
                .qualified_position(item, name)
                .ok_or_else(|| SQLError::UnknownColumn(name.into()))?;
            (range.addresses[pos], &range.lookup, pos)
        } else {
            if !self.local.has_unqualified_column(name) {
                return outer();
            }
            if self.local.column_is_ambiguous(name) {
                return Err(SQLError::AmbiguousColumn(name.into()));
            }
            let pos = self
                .local
                .unqualified_position(name)
                .ok_or_else(|| SQLError::UnknownColumn(name.into()))?;
            (self.addresses[pos], &self.local, pos)
        };
        let ty = schema.column_type(pos).ok_or_else(|| {
            crate::catalog::node_tree::invalid("catalog column has no declared type")
        })?;
        self.note_read(address);
        self.variable_at(
            address,
            ty,
            i64::from(schema.column_collation(pos).unwrap_or(0)),
        )
        .map(ExpressionReference::Variable)
    }
}
