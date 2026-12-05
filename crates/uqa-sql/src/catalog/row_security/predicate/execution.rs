//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{PolicyRange, StoredPolicyPredicate};
use crate::{
    ast::{Expr, FromClause},
    catalog::{node_tree::deparse::RangeRelation, stored_ast::visit_expression_sources},
    RowSchema, SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionMap, ProductionVec};

impl PolicyRange {
    /// Match live names by attribute number, retaining each alias's position in the definition-time range.
    fn visit_live_columns<'a>(
        &'a self,
        current: &'a RangeRelation,
        control: &ProductionControl<'_>,
        mut visit: impl FnMut(usize, &'a str, &'a str) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut live = ProductionMap::new(*control);
        for (number, name) in &current.columns {
            live.insert_copy(*number, name.as_str())?;
        }
        let declared = self
            .columns
            .iter()
            .enumerate()
            .filter_map(|(slot, name)| name.as_deref().map(|name| (slot, name)));
        for (position, (slot, original)) in declared.enumerate() {
            control.check()?;
            let number = i16::try_from(slot + 1)
                .map_err(|_| SQLError::Internal("invalid stored policy attribute number".into()))?;
            if let Some(name) = live.get(&number) {
                visit(position, original, name)?;
            }
        }
        Ok(())
    }

    /// Retain the original namespace only when the current owner or its numbered attributes have changed.
    pub fn bind_row(
        &self,
        current: &RangeRelation,
        control: &ProductionControl<'_>,
    ) -> Result<Option<PolicyRowBinding>, SQLError> {
        let original =
            crate::catalog::resolution::bound_relation_identity_with_control(&self.name, control)?;
        let mut same = original.name == current.identity.name;
        let mut count = 0;
        self.visit_live_columns(current, control, |_, declared, live| {
            same &= declared == live;
            count += 1;
            Ok(())
        })?;
        if same && count == current.columns.len() && count == self.columns.iter().flatten().count()
        {
            return Ok(None);
        }
        let mut names = ProductionVec::new(*control);
        self.visit_live_columns(current, control, |_, declared, live| {
            let (declared, first) = control.copy_text(declared)?.into_parts();
            let (live, second) = control.copy_text(live)?.into_parts();
            names
                .push_produced(control.finish((declared, live), control.combine(first, second))?)?;
            Ok(())
        })?;
        Ok(Some(PolicyRowBinding {
            declared: control.copy_text(&original.name)?,
            current: control.copy_text(&current.identity.name)?,
            columns: names.finish()?,
        }))
    }
}

/// The policy owner's definition-time names and their current physical source columns.
pub struct PolicyRowBinding {
    declared: Produced<String>,
    current: Produced<String>,
    columns: Produced<Vec<(String, String)>>,
}

impl PolicyRowBinding {
    pub fn row_schema(
        &self,
        input: &RowSchema,
        control: &ProductionControl<'_>,
    ) -> Result<RowSchema, SQLError> {
        let mut slots = ProductionVec::new(*control);
        for (declared, live) in self.columns.iter() {
            let slot = input
                .unqualified_position(live)
                .ok_or_else(|| SQLError::UnknownColumn(live.clone()))?;
            slots.push_copy((declared.as_str(), slot))?;
        }
        let projected = RowSchema::with_qualified_source_with_control(
            input,
            &self.declared,
            slots.iter().copied(),
            control,
        )?;
        if let Some(ty) = crate::schema::ScalarTypeSchema::whole_row_type(input, &self.current) {
            return projected.with_relation_row_type_with_control(&self.declared, ty, control);
        }
        Ok(projected)
    }
}

impl StoredPolicyPredicate {
    /// Prepare the original lexical scopes over the current relations and attributes selected by the definition. The AST retains its resolved routines, types, join aliases and correlated qualifiers.
    pub fn execution_expression(
        &self,
        mut resolve: impl FnMut(u32) -> Result<RangeRelation, SQLError>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Expr>, SQLError> {
        let (mut expression, mut memory) =
            crate::plan::copy::copy_syntax_with_control(&self.expression, control)?.into_parts();
        let mut sources = self.sources.iter();
        visit_expression_sources(&mut expression, control, &mut |source| {
            let FromClause::Table {
                name,
                bound_columns,
                column_aliases,
                ..
            } = source
            else {
                return Ok(());
            };
            let range = sources.next().ok_or_else(invalid_ranges)?;
            let current = resolve(range.relation_oid)?;
            let mut physical = ProductionVec::new(*control);
            let mut aliases = ProductionVec::new(*control);
            range.visit_live_columns(&current, control, |position, declared, live| {
                physical.push_produced(control.copy_text(live)?)?;
                let alias = column_aliases
                    .get(position)
                    .map_or(declared, String::as_str);
                aliases.push_produced(control.copy_text(alias)?)?;
                Ok(())
            })?;
            let (identity, owner) = current
                .identity
                .qualified_name_with_control(control)?
                .into_parts();
            *name = identity;
            memory = control.combine(memory.take(), owner);
            let (columns, owner) = physical.finish()?.into_parts();
            *bound_columns = Some(columns);
            memory = control.combine(memory.take(), owner);
            let (names, owner) = aliases.finish()?.into_parts();
            *column_aliases = names;
            memory = control.combine(memory.take(), owner);
            Ok(())
        })?;
        if sources.next().is_some() {
            return Err(invalid_ranges());
        }
        Ok(control.finish(expression, memory)?)
    }
}

fn invalid_ranges() -> SQLError {
    SQLError::Internal("stored policy source count differs from its bound syntax".into())
}
