//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Creation-time expansion of rewrite-rule OLD/NEW row stars.

use crate::catalog::events::TriggerInput;
use std::collections::BTreeSet;

use crate::ast::{ColumnType, Expr, RuleEvent, Statement};
use crate::plpgsql::{ResolvedVariable, VariableResolver};
use crate::SQLError;

pub fn expand_rule_action_row_stars(
    catalog: &dyn super::RuleSourceCatalog,
    action: &Statement,
    action_columns: &BTreeSet<String>,
    event_columns: &[(String, ColumnType)],
    event: RuleEvent,
) -> Result<Statement, SQLError> {
    super::bind_rule_action(
        catalog,
        action,
        action_columns,
        &mut RuleRowStarExpander {
            columns: event_columns,
            event,
        },
    )
}

struct RuleRowStarExpander<'a> {
    columns: &'a [(String, ColumnType)],
    event: RuleEvent,
}

impl VariableResolver for RuleRowStarExpander<'_> {
    fn expand_with_control(
        &mut self,
        qualifier: &str,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<Vec<Expr>>>, SQLError> {
        control.check()?;
        let Some(input) = TriggerInput::resolve(qualifier) else {
            return Ok(None);
        };
        input.check_rule(self.event)?;
        let production = crate::plan::copy::SyntaxProduction::new(*control);
        let mut values = production.vector(self.columns.len())?;
        for (column, _) in self.columns {
            values.push(Expr::QualifiedColumn {
                qualifier: production.text(qualifier)?,
                column: production.text(column)?.into(),
            })?;
        }
        let values = values.finish()?;
        Ok(Some(production.finish(values)?))
    }

    fn resolve_name(&mut self, name: &str) -> Result<Option<ResolvedVariable>, SQLError> {
        if let Some(input) = TriggerInput::resolve(name) {
            input.check_rule(self.event)?;
        }
        Ok(None)
    }

    fn resolve_qualified(
        &mut self,
        _qualifier: &str,
        _column: &str,
    ) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn resolve_param(&mut self, _index: usize) -> Result<Option<ResolvedVariable>, SQLError> {
        Ok(None)
    }

    fn rewrite_qualified_star(&mut self, qualifier: &str) -> Result<Option<Vec<Expr>>, SQLError> {
        let Some(input) = TriggerInput::resolve(qualifier) else {
            return Ok(None);
        };
        input.check_rule(self.event)?;
        Ok(Some(
            self.columns
                .iter()
                .map(|(column, _)| Expr::qualified_column(qualifier, column))
                .collect(),
        ))
    }

    fn rewrite_qualified_whole_row(&mut self, qualifier: &str) -> Result<Option<Expr>, SQLError> {
        if let Some(input) = TriggerInput::resolve(qualifier) {
            input.check_rule(self.event)?;
        }
        Ok(None)
    }
}
