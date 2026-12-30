//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The two range entries exposed by a trigger or rewrite rule.
use crate::{
    ast::{ColumnDef, RuleEvent},
    catalog::events::definition::EventAnalysisContext,
    schema::{
        columns::SystemAttribute,
        constraints::{predicate_row_schema, PredicateRow},
        RangeOrigin,
    },
    ColumnType, RowSchema, SQLError,
};
use uqa_core::memory::ProductionControl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerInput {
    Old,
    New,
}

impl TriggerInput {
    pub(crate) const ALL: [Self; 2] = [Self::Old, Self::New];

    pub const fn qualifier(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }

    pub fn resolve(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|input| input.qualifier() == name)
    }

    pub(crate) fn check_rule(self, event: RuleEvent) -> Result<(), SQLError> {
        if self.visible(event) {
            return Ok(());
        }
        Err(SQLError::Routine {
            sqlstate: "42P17".into(),
            message: format!(
                "ON {} rule cannot use {}",
                event.sql_name(),
                self.qualifier().to_ascii_uppercase()
            ),
        })
    }

    pub(crate) const fn visible(self, event: RuleEvent) -> bool {
        match self {
            Self::Old => matches!(event, RuleEvent::Update | RuleEvent::Delete),
            Self::New => matches!(event, RuleEvent::Update | RuleEvent::Insert),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum EventPredicate {
    Trigger,
    Rule(RuleEvent),
}

impl EventPredicate {
    fn includes(self, input: TriggerInput) -> bool {
        match self {
            Self::Trigger => true,
            Self::Rule(event) => input.visible(event),
        }
    }

    pub(crate) fn input(
        self,
        context: &EventAnalysisContext<'_>,
        table: &str,
        columns: &[ColumnDef],
        kind: crate::catalog::resolution::RelationKind,
    ) -> Result<RowSchema, SQLError> {
        let attributes = if kind.has_system_columns() {
            SystemAttribute::ROW_ATTRIBUTES.as_slice()
        } else {
            &[]
        };
        let control = ProductionControl::uncontrolled();
        let (row_type, visible) = context.stored_routines.with_scope_result(|scope| {
            let binding = scope.binding_context()?;
            let row = binding
                .catalog
                .relation_row_type(&binding.resolution, table)?;
            // The event relation is already bound. A name in the written
            // condition still resolves in the defining session's search path.
            let lookup = crate::catalog::resolution::RelationNameResolution {
                lookup_mode: crate::catalog::resolution::RelationLookupMode::Dynamic,
                ..binding.resolution
            };
            let visible = row
                .as_ref()
                .map(|ty| {
                    binding
                        .catalog
                        .row_type_visible_with_control(&lookup, ty, &control)
                })
                .transpose()?
                .unwrap_or(false);
            Ok((row.map(ColumnType::Composite), visible))
        })?;
        let origin = match &row_type {
            Some(ColumnType::Composite(ty)) => RangeOrigin {
                name: Some(&ty.name),
                schema: Some(&ty.schema),
                visible,
            },
            _ => RangeOrigin::default(),
        };
        let range = |input: TriggerInput| {
            let qualifier = input.qualifier();
            let row = predicate_row_schema(
                qualifier,
                columns,
                row_type.as_ref().map(PredicateRow::Alias),
                attributes,
                &control,
            )?;
            RowSchema::with_relation_diagnostic_namespace(&row, qualifier, origin, &control)
        };
        let old = range(TriggerInput::Old)?;
        let new = range(TriggerInput::New)?;
        let hide = |visible: &RowSchema, hidden: &RowSchema, input: TriggerInput| {
            RowSchema::with_unavailable_relation(visible, hidden, input.qualifier(), &control)
        };
        let visible = match (
            self.includes(TriggerInput::Old),
            self.includes(TriggerInput::New),
        ) {
            (true, true) => return crate::binding::join_condition_input(&old, &new, &control),
            (true, false) => hide(&old, &new, TriggerInput::New),
            (false, true) => hide(&new, &old, TriggerInput::Old),
            (false, false) => hide(
                &hide(&RowSchema::default(), &old, TriggerInput::Old)?,
                &new,
                TriggerInput::New,
            ),
        }?;
        visible.with_diagnostic_range_order(&[&old, &new], &control)
    }

    pub(crate) fn analyze(
        self,
        context: &EventAnalysisContext<'_>,
        plan: &mut crate::plan::ExpressionPlan,
        input: &RowSchema,
    ) -> Result<Option<ColumnType>, SQLError> {
        context.stored_routines.with_scope_result(|scope| {
            crate::binding::analyze_event_predicate(
                context,
                plan,
                input,
                &scope.binding_context()?,
                self,
            )
        })
    }
}
