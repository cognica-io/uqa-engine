//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An aggregate belongs to the nearest query that supplies an argument or filter variable. Observe the references while their actual SQL namespaces and selected overloads are available.

use super::{error, ownership::AnalysisVec};
use crate::binding::production::BindingNameSet;
use crate::semantics::sets::placement::SetPlacement;
use crate::{RowSchema, SQLError, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl};

struct QueryLevel {
    outer: Option<RowSchema>,
    source: Option<RowSchema>,
    enclosing_clause: SetPlacement,
    ctes: BindingNameSet,
}

#[derive(Default)]
struct References {
    variable: Option<usize>,
    aggregate: Option<usize>,
    cte: Option<(usize, Produced<String>)>,
}

impl References {
    fn check_cte(&self, owner: usize) -> Result<(), SQLError> {
        if let Some((_, alias)) = self.cte.as_ref().filter(|(depth, _)| *depth > owner) {
            return Err(SQLError::Diagnostic {
                sqlstate: "0A000".into(),
                message: "outer-level aggregate cannot use a nested CTE".into(),
                detail: Some(format!(
                    "CTE \"{}\" is below the aggregate's semantic level.",
                    alias.as_str()
                )),
                hint: None,
            });
        }
        Ok(())
    }
}

struct Call {
    depth: usize,
    arguments: References,
    direct: References,
    reading_direct: bool,
}

impl Call {
    fn references(&mut self, level: usize) -> Option<&mut References> {
        (level <= self.depth).then_some(if self.reading_direct {
            &mut self.direct
        } else {
            &mut self.arguments
        })
    }

    fn owner(&self) -> Result<usize, SQLError> {
        let level = self
            .arguments
            .variable
            .max(self.arguments.aggregate)
            .unwrap_or(self.depth);
        if self.arguments.aggregate == Some(level) {
            return Err(error(
                "42803",
                "aggregate function calls cannot be nested".into(),
            ));
        }
        self.arguments.check_cte(level)?;
        if self.direct.variable.is_some_and(|direct| direct > level) {
            return Err(error("42803", "outer-level aggregate cannot contain a lower-level variable in its direct arguments".into()));
        }
        if self.direct.aggregate.is_some_and(|direct| direct >= level) {
            return Err(error(
                "42803",
                "aggregate function calls cannot be nested".into(),
            ));
        }
        self.direct.check_cte(level)?;
        Ok(level)
    }
}

pub(super) struct AggregateLevels {
    queries: AnalysisVec<QueryLevel>,
    calls: AnalysisVec<Call>,
}

impl AggregateLevels {
    pub(super) fn new(control: &ProductionControl<'_>) -> Self {
        Self {
            queries: AnalysisVec::new(control),
            calls: AnalysisVec::new(control),
        }
    }

    pub(super) fn enter_query(
        &mut self,
        outer: Option<&RowSchema>,
        enclosing_clause: SetPlacement,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.queries.push(
            QueryLevel {
                outer: outer.cloned(),
                source: None,
                enclosing_clause,
                ctes: BindingNameSet::new(),
            },
            control,
        )
    }

    pub(super) fn leave_query(&mut self) {
        self.queries.truncate(self.queries.len() - 1);
    }

    pub(super) fn replace_source(&mut self, source: Option<RowSchema>) -> Option<RowSchema> {
        std::mem::replace(&mut self.queries.last_mut()?.source, source)
    }

    pub(super) fn declare_cte(
        &mut self,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if let Some(query) = self.queries.last_mut() {
            query.ctes.insert_with_control(name, control)?;
        }
        Ok(())
    }

    /// Record the visible WITH declaration selected by relation binding. A CTE local to an argument subquery has no bearing on the enclosing call.
    pub(super) fn read_cte(
        &mut self,
        name: &str,
        alias: &str,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if self.calls.is_empty() {
            return Ok(());
        }
        for (index, query) in self.queries.iter().enumerate().rev() {
            control.check()?;
            if query.ctes.contains(name) {
                let level = index + 1;
                for call in &mut self.calls {
                    control.check()?;
                    if let Some(references) = call.references(level) {
                        if references
                            .cte
                            .as_ref()
                            .is_none_or(|(prior, _)| level > *prior)
                        {
                            references.cte = Some((level, control.copy_text(alias)?));
                        }
                    }
                }
                break;
            }
        }
        Ok(())
    }

    pub(super) fn enter_call(
        &mut self,
        direct: bool,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        self.calls.push(
            Call {
                depth: self.queries.len(),
                reading_direct: direct,
                arguments: References::default(),
                direct: References::default(),
            },
            control,
        )
    }

    pub(super) fn finish_direct_arguments(&mut self) {
        if let Some(call) = self.calls.last_mut() {
            call.reading_direct = false;
        }
    }

    pub(super) fn leave_call(&mut self) {
        self.calls.truncate(self.calls.len() - 1);
    }

    pub(super) fn observe(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if self.calls.is_empty() {
            return Ok(());
        }
        let Some(reference) = Reference::bound(expression, input) else {
            return Ok(());
        };
        let mut row = input;
        let mut level = self.queries.len();
        for query in self.queries.iter().rev() {
            control.check()?;
            let Some(outer) = &query.outer else { break };
            if !reference.resolves_in_outer(row, outer, query.source.as_ref()) {
                break;
            }
            row = outer;
            level -= 1;
        }
        for call in &mut self.calls {
            control.check()?;
            if let Some(references) = call.references(level) {
                references.variable = references.variable.max(Some(level));
            }
        }
        Ok(())
    }

    pub(super) fn finish_aggregate(
        &mut self,
        clause: SetPlacement,
        control: &ProductionControl<'_>,
    ) -> Result<usize, SQLError> {
        let (call, enclosing) = self
            .calls
            .split_last_mut()
            .expect("selected aggregate call");
        let level = call.owner()?;
        if level > 0 {
            self.queries
                .get(level)
                .map_or(clause, |query| query.enclosing_clause)
                .admit_aggregate()?;
        }
        for parent in enclosing {
            control.check()?;
            if let Some(references) = parent.references(level) {
                references.aggregate = references.aggregate.max(Some(level));
            }
        }
        Ok(level)
    }
}

enum Reference<'a> {
    Column(Option<&'a str>, &'a str),
    WholeRow(&'a str),
    Internal(crate::ast::InternalColumnRef),
}

impl<'a> Reference<'a> {
    fn bound(expression: &'a ScalarExpr, input: &RowSchema) -> Option<Self> {
        if let Some(name) =
            crate::type_resolution::field_selection::whole_row_qualifier(expression, input)
        {
            return Some(Self::WholeRow(name));
        }
        match expression {
            ScalarExpr::Column(name) => Some(Self::Column(None, name)),
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                Some(Self::Column(Some(qualifier), column))
            }
            ScalarExpr::InternalColumn(id) => Some(Self::Internal(*id)),
            _ => None,
        }
    }

    fn slot(&self, schema: &RowSchema) -> Option<usize> {
        match self {
            Self::Column(None, name) => schema.column_slot(name),
            Self::Column(Some(qualifier), name) => schema.qualified_slot(qualifier, name),
            Self::Internal(id) => schema.internal_slot(*id),
            Self::WholeRow(_) => None,
        }
    }

    fn resolves(&self, schema: &RowSchema) -> bool {
        match self {
            Self::Column(None, name) => schema.has_unqualified_column(name),
            Self::Column(Some(qualifier), _) | Self::WholeRow(qualifier) => {
                schema.has_qualifier(qualifier)
            }
            Self::Internal(id) => schema.internal_slot(*id).is_some(),
        }
    }

    fn resolves_in_outer(
        &self,
        input: &RowSchema,
        outer: &RowSchema,
        source: Option<&RowSchema>,
    ) -> bool {
        let Some(boundary) = input.physical_width().checked_sub(outer.physical_width()) else {
            return false;
        };
        if let Some(slot) = self.slot(input) {
            return slot >= boundary && self.slot(outer) == Some(slot - boundary);
        }
        // Whole rows and virtual columns have no value slot. The innermost visible relation or column wins even for a zero-column source.
        if source.is_some_and(|source| self.resolves(source)) {
            return false;
        }
        if let Self::WholeRow(qualifier) | Self::Column(Some(qualifier), _) = self {
            if input.has_qualified_slot_before(qualifier, boundary) {
                return false;
            }
        }
        self.resolves(outer)
    }
}
