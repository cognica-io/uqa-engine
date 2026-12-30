//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An aggregate belongs to the nearest query that supplies an argument or filter variable. Observe the references while their actual SQL namespaces and selected overloads are available.

use super::ownership::{AnalysisIdentity, AnalysisVec};
use crate::binding::production::BindingNameSet;
use crate::plan::{QueryBlockPlan, QueryPlan};
use crate::semantics::sets::placement::SetPlacement;
use crate::{RowSchema, SQLError, ScalarExpr};
use uqa_core::memory::{Produced, ProductionControl};

struct QueryLevel {
    outer: Option<RowSchema>,
    source: Option<RowSchema>,
    enclosing_clause: SetPlacement,
    ctes: BindingNameSet,
    entered: QueryPosition,
    field: QueryField,
    next_sibling: usize,
    grouped_outputs: AnalysisVec<AnalysisIdentity<QueryPlan>>,
}

impl QueryLevel {
    fn next_position(&mut self, field: QueryField) -> QueryPosition {
        let sibling = self.next_sibling;
        self.next_sibling += 1;
        QueryPosition { field, sibling }
    }
}

/// Query fields in the order in which `PostgreSQL` visits expressions and range entries for aggregate ownership.
#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum QueryField {
    #[default]
    TargetList,
    JoinConditions,
    Where,
    Having,
    Offset,
    Limit,
    WindowFrame,
    CTEList,
    RangeTable,
    // The actual grouping expressions are visited in the final grouping range entry.
    // A replaced target or HAVING expression cannot precede that entry.
    GroupedOutput,
}

impl QueryField {
    pub(super) fn for_placement(placement: SetPlacement) -> Option<Self> {
        Some(match placement {
            SetPlacement::Expanding => Self::TargetList,
            SetPlacement::JoinCondition => Self::JoinConditions,
            SetPlacement::Where => Self::Where,
            SetPlacement::Having => Self::Having,
            SetPlacement::Offset => Self::Offset,
            SetPlacement::Limit => Self::Limit,
            SetPlacement::WindowFrame(_) => Self::WindowFrame,
            SetPlacement::GroupBy
            | SetPlacement::Values
            | SetPlacement::FromFunction
            | SetPlacement::FromSubquery => Self::RangeTable,
            // Expressions such as an aggregate's FILTER stay inside the field containing the call.
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
struct QueryPosition {
    field: QueryField,
    sibling: usize,
}

struct CTERead {
    level: usize,
    alias: Produced<String>,
    path: AnalysisVec<QueryPosition>,
}

#[derive(Default)]
struct References {
    levels: crate::semantics::sets::AggregateReferences,
    aggregate_position: Option<u32>,
    variable_position: Option<u32>,
    cte: Option<CTERead>,
}

impl References {
    fn read_cte(
        &mut self,
        level: usize,
        alias: &str,
        path: impl Iterator<Item = QueryPosition> + Clone,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if self.cte.as_ref().is_some_and(|prior| {
            level < prior.level
                || (level == prior.level && !path.clone().cmp(prior.path.iter().copied()).is_lt())
        }) {
            return Ok(());
        }
        let mut positions = AnalysisVec::new(control);
        for position in path {
            positions.push(position, control)?;
        }
        self.cte = Some(CTERead {
            level,
            alias: control.copy_text(alias)?,
            path: positions,
        });
        Ok(())
    }

    fn check_cte(&self, owner: usize) -> Result<(), SQLError> {
        if let Some(read) = self.cte.as_ref().filter(|read| read.level > owner) {
            return Err(SQLError::Diagnostic {
                sqlstate: "0A000".into(),
                message: "outer-level aggregate cannot use a nested CTE".into(),
                detail: Some(format!(
                    "CTE \"{}\" is below the aggregate's semantic level.",
                    read.alias.as_str()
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
    window: Option<WindowInput>,
}

#[derive(Clone, Copy)]
struct WindowInput {
    position: Option<u32>,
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
        if let Some(window) = self.window {
            return Err(super::error(
                "42803",
                "aggregate function calls cannot contain window function calls".into(),
            )
            .at_position(window.position));
        }
        let level = self
            .arguments
            .levels
            .owner(self.depth)
            .map_err(|error| error.at_position(self.arguments.aggregate_position))?;
        self.arguments.check_cte(level)?;
        self.direct.levels.validate_direct(level).map_err(|error| {
            error.at_position(
                if self.direct.levels.variable.is_some_and(|read| read > level) {
                    self.direct.variable_position
                } else {
                    self.direct.aggregate_position
                },
            )
        })?;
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
        plan: Option<&QueryPlan>,
        outer: Option<&RowSchema>,
        enclosing_clause: SetPlacement,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let entered = self
            .queries
            .last_mut()
            .map_or_else(QueryPosition::default, |parent| {
                let field = if matches!(parent.field, QueryField::TargetList | QueryField::Having)
                    && plan.is_some_and(|query| {
                        parent
                            .grouped_outputs
                            .contains(&AnalysisIdentity::from(query))
                    }) {
                    QueryField::GroupedOutput
                } else {
                    parent.field
                };
                parent.next_position(field)
            });
        self.queries.push(
            QueryLevel {
                outer: outer.cloned(),
                source: None,
                enclosing_clause,
                ctes: BindingNameSet::new(),
                entered,
                field: QueryField::TargetList,
                next_sibling: 0,
                grouped_outputs: AnalysisVec::new(control),
            },
            control,
        )
    }

    pub(super) fn leave_query(&mut self) {
        self.queries.truncate(self.queries.len() - 1);
    }

    pub(super) fn grouped_outputs(
        &mut self,
        block: &QueryBlockPlan,
        input: &RowSchema,
        outer: Option<&RowSchema>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if self.calls.is_empty() {
            return Ok(());
        }
        let Some(query) = self.queries.last_mut() else {
            return Ok(());
        };
        crate::semantics::grouping_sets::visit_grouped_subqueries(
            block,
            input,
            outer,
            control,
            |child| {
                query
                    .grouped_outputs
                    .push(AnalysisIdentity::from(child), control)
            },
        )
    }

    pub(super) fn replace_source(&mut self, source: Option<RowSchema>) -> Option<RowSchema> {
        std::mem::replace(&mut self.queries.last_mut()?.source, source)
    }

    pub(super) fn replace_field(&mut self, field: QueryField) -> Option<QueryField> {
        Some(std::mem::replace(
            &mut self.queries.last_mut()?.field,
            field,
        ))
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
        let Some(current) = self.queries.last_mut() else {
            return Ok(());
        };
        let entry = current.next_position(QueryField::RangeTable);
        for (index, query) in self.queries.iter().enumerate().rev() {
            control.check()?;
            if query.ctes.contains(name) {
                let level = index + 1;
                for call in &mut self.calls {
                    control.check()?;
                    let path = self.queries[call.depth..]
                        .iter()
                        .map(|query| query.entered)
                        .chain(std::iter::once(entry));
                    if let Some(references) = call.references(level) {
                        references.read_cte(level, alias, path, control)?;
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
                window: None,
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
                if references.levels.variable.is_none_or(|old| level > old) {
                    references.levels.variable = Some(level);
                    references.variable_position = expression.reference_position();
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish_window(
        &mut self,
        position: Option<u32>,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        let (call, enclosing) = self.calls.split_last_mut().expect("selected window call");
        if let Some(window) = call.window {
            return Err(
                super::error("42P20", "window function calls cannot be nested".into())
                    .at_position(window.position),
            );
        }
        // A window inside a scalar subquery belongs to that query, even
        // when its arguments only read columns of an outer query.
        for parent in enclosing
            .iter_mut()
            .rev()
            .take_while(|outer| outer.depth == call.depth)
        {
            control.check()?;
            parent.window.get_or_insert(WindowInput { position });
        }
        Ok(())
    }

    pub(super) fn finish_aggregate(
        &mut self,
        position: Option<u32>,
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
                .admit_aggregate()
                .map_err(|error| error.at_position(position))?;
        }
        for parent in enclosing {
            control.check()?;
            if let Some(references) = parent.references(level) {
                if references.levels.aggregate.is_none_or(|old| level > old) {
                    references.levels.aggregate = Some(level);
                    references.aggregate_position = position;
                }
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
