//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL routine parameters are the outermost namespace. An ordinary
//! column wins, then a function-qualified parameter, then an attribute.

use super::{
    RoutineParameterScope, RoutineResolution, RowSchema, SQLError, ScalarExpr, SchemaScope,
    ROUTINE_PARAMETERS,
};
use crate::{plan::OwnedScalarExpr, ColumnType};
use uqa_core::memory::ProductionControl;

#[derive(Clone, Copy, Debug)]
pub(in crate::binding) enum ParameterReference {
    Value(usize),
    Expand(usize),
    Field(usize),
}

impl ParameterReference {
    pub(in crate::binding) const fn number(self) -> usize {
        match self {
            Self::Value(number) | Self::Expand(number) | Self::Field(number) => number,
        }
    }

    pub(in crate::binding) fn apply(
        self,
        original: &ScalarExpr,
        control: &ProductionControl<'_>,
    ) -> Result<OwnedScalarExpr, SQLError> {
        let base = ScalarExpr::Param(self.number()).copy_for_rewrite(control)?;
        match self {
            Self::Value(_) => Ok(base),
            Self::Expand(_) => Ok(base.select_all_fields(control)?),
            Self::Field(_) => {
                let ScalarExpr::QualifiedColumn { column, .. } = original else {
                    unreachable!("selected parameter attribute")
                };
                Ok(base.select_field(column, control)?)
            }
        }
    }
}

type DefinitionCandidate<'a> = (Option<&'a str>, &'a crate::ast::ReferenceName);

impl RoutineParameterScope {
    pub(crate) fn definition_candidate<'a>(
        &self,
        expression: &'a crate::ast::Expr,
    ) -> Result<Option<DefinitionCandidate<'a>>, SQLError> {
        use crate::ast::Expr;
        let (owner, column) = match expression {
            Expr::Column(name) => (None, name),
            Expr::QualifiedStar(name) => (name.namespace()?, name),
            Expr::QualifiedColumn { qualifier, column } => (Some(qualifier.as_str()), column),
            _ => return Ok(None),
        };
        Ok(self.candidate(owner, column).then_some((owner, column)))
    }

    pub(super) fn named_index(&self, name: &str) -> Option<usize> {
        self.data
            .names
            .iter()
            .position(|candidate| !candidate.is_empty() && candidate == name)
    }

    /// A relation alias never enters the schema-qualified namespace.
    /// Resolve a reference in a SQL body against its visible source first.
    fn qualified_input(
        &self,
        owner: &str,
        name: &str,
        schema: &RowSchema,
    ) -> Result<Option<usize>, SQLError> {
        if schema.names_relation_in_schema(owner, name) {
            return Ok(None);
        }
        if owner == self.data.function && Self::reaches(schema) {
            if let Some(index) = self.named_index(name) {
                return Ok(Some(index));
            }
        }
        if self.names_relation(schema, name) {
            return Err(RowSchema::inaccessible_qualifier(name, false));
        }
        Ok(None)
    }

    pub(in crate::binding) fn star_parameter(
        &self,
        name: &crate::ast::ReferenceName,
        schema: &RowSchema,
    ) -> Result<Option<usize>, SQLError> {
        if let Some(owner) = name.namespace()? {
            return self.qualified_input(owner, name, schema);
        }
        Ok(
            if Self::reaches(schema) && !self.names_relation(schema, name) {
                self.named_index(name)
            } else {
                None
            },
        )
    }

    fn attribute_candidate(
        &self,
        qualifier: &str,
        column: &crate::ast::ReferenceName,
        schema: &RowSchema,
    ) -> Result<Option<usize>, SQLError> {
        if let Some(owner) = column.namespace()? {
            return self.qualified_input(owner, qualifier, schema);
        }
        if !Self::reaches(schema)
            || schema.has_qualified_column(qualifier, column)
            || schema.qualified_column_is_ambiguous(qualifier, column)
            || schema.columns_are_open(Some(qualifier))
        {
            return Ok(None);
        }
        Ok(self.named_index(qualifier))
    }
}

impl SchemaScope {
    pub(in crate::binding) fn routine_parameter_reference(
        &self,
        expression: &ScalarExpr,
        schema: &RowSchema,
        routines: &dyn RoutineResolution,
    ) -> Result<Option<ParameterReference>, SQLError> {
        let Some(parameters) = &self.routine_parameters else {
            return Ok(None);
        };
        if let ScalarExpr::Param(number) = expression {
            return Ok(parameters
                .input_collation
                .map(|_| ParameterReference::Value(*number)));
        }
        if let ScalarExpr::QualifiedStar(name) = expression {
            return Ok(parameters
                .star_parameter(name, schema)?
                .map(|index| ParameterReference::Value(index + 1)));
        }
        if let Some(position) = parameters.parameter(expression, schema) {
            return Ok(Some(ParameterReference::Value(position + 1)));
        }
        let ScalarExpr::QualifiedColumn { qualifier, column } = expression else {
            return Ok(None);
        };
        let Some(index) = parameters.attribute_candidate(qualifier, column, schema)? else {
            return Ok(None);
        };
        let Some(ColumnType::Composite(reference)) = parameters
            .schema()
            .internal_type(ROUTINE_PARAMETERS.column(index))
            .map(crate::type_resolution::base_type)
        else {
            return Ok(None);
        };
        let Some(catalog) = routines.composite_types() else {
            return Ok(None);
        };
        let descriptor = crate::expr::composites::descriptor_with_control(
            Some(catalog),
            reference.oid,
            &self.control(),
        )?;
        Ok(descriptor
            .attribute(column)
            .map(|_| ParameterReference::Field(index + 1)))
    }

    pub(in crate::binding) fn canonicalize_routine_parameters(
        &self,
        expression: &mut ScalarExpr,
        schema: &RowSchema,
        routines: &dyn RoutineResolution,
    ) -> Result<(), SQLError> {
        if self.routine_parameters.is_none() {
            return Ok(());
        }
        expression.try_visit_post_mut(&mut |node| {
            if let Some(selected) = self.routine_parameter_reference(node, schema, routines)? {
                *node = selected
                    .apply(node, &ProductionControl::uncontrolled())?
                    .into_rewrite_parts()
                    .0;
            }
            Ok(())
        })
    }
}

impl ParameterReference {
    pub(in crate::binding) fn syntax(self, name: &str) -> crate::ast::Expr {
        use crate::ast::{Expr, FunctionDispatch};
        let value = Expr::Param(self.number());
        match self {
            Self::Value(_) => value,
            Self::Expand(_) => {
                Expr::dispatched_call(FunctionDispatch::FieldSelect, vec![value, Expr::Star])
            }
            Self::Field(_) => Expr::dispatched_call(
                FunctionDispatch::FieldSelect,
                vec![value, Expr::Literal(uqa_core::Value::Str(name.to_owned()))],
            ),
        }
    }
}
