//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered parameter occurrences and their independently resolved SQL types.

use super::ownership::{AnalysisIdentity, AnalysisMap, AnalysisType, AnalysisVec};
use crate::binding::routine_parameters::ParameterReference;
use crate::catalog::collations::derivation::Derivation;
use crate::{
    plan::{OwnedScalarExpr, UnifiedPlan},
    ColumnType, SQLError, SQLParam, ScalarExpr,
};
use uqa_core::memory::{OwnedProductionControl, Produced, ProductionControl, ProductionVec};
use uqa_core::Value;

mod application;
pub(super) mod expansion;
use expansion::FieldExpansions;
mod callbacks;
pub(super) use callbacks::{InputCatalogs, LiteralInput};
mod call_collations;
mod collations;
mod completion;
mod constants;
mod expression_type;
mod grouping;
mod inputs;
mod results;
mod rows;
mod selection;
pub(super) use call_collations::CallCollations;

/// Only an entire range variable can supply the fields of a record
/// argument without an explicit row constructor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordOrigin {
    Expression,
    Column,
    WholeRow,
}

pub(super) struct ExpressionType {
    pub(super) ty: Option<AnalysisType>,
    /// Selected output and deferred collation diagnostics from the same typed children.
    pub(super) derivation: Derivation,
    /// Field selection observes a ROW input before the enclosing expression's collation assignment.
    pub(super) initial_collation: u32,
    pub(super) record_fields: Option<crate::schema::RecordFields>,
    pub(super) record_descriptor: Option<std::sync::Arc<crate::schema::RecordDescriptor>>,
    /// A record variable without a registered descriptor has a different field diagnostic from a computed record.
    pub(super) record_origin: RecordOrigin,
    /// Fields of a transformed ROW constructor. Named constructors retain their coerced inputs in physical attribute order.
    pub(super) row_constructor: Option<AnalysisVec<Self>>,
    occurrence: Option<usize>,
    // SQL unknown literals and parameters accept context coercion. Native
    // callbacks with no declared result type stay unresolved until execution.
    unknown: UnknownOrigin,
    /// The text of an `unknown` string literal, which the selected type's input function reads when a context coerces it.
    literal: Option<(AnalysisIdentity<ScalarExpr>, Produced<String>)>,
    collation: Option<AnalysisIdentity<ScalarExpr>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnknownOrigin {
    Deferred,
    Literal,
    Parameter,
    NonConstant,
}

pub(super) struct ParameterTypes<'a, I = InputCatalogs<'a>> {
    pub(super) collations: super::collations::PendingCollations,
    types: AnalysisVec<Option<Produced<ColumnType>>>,
    fixed_values: Option<&'a [SQLParam]>,
    occurrences: AnalysisVec<(usize, Option<Produced<ColumnType>>)>,
    input_constants: Option<InputConstants>,
    clause_inputs: collations::CollationInputs,
    inputs: I,
    pub(super) stored_literal_syntax: bool,
    call_collations: Option<CallCollations>,
    /// The immediate child completed by a suspended scalar projection.
    pub(super) completed_scalar_input:
        Option<(AnalysisIdentity<crate::plan::QueryPlan>, crate::RowSchema)>,
    /// Layout restoration supplies its own output. Ordinary plan preparation records layouts in the input selections.
    query_schemas: Option<&'a mut QuerySchemas>,
    subquery_labels: SubqueryLabels,
    /// Generated field references remain at stable addresses throughout analysis, including inference that does not retain an executable plan.
    row_expansions: RowExpansions,
    field_expansions: FieldExpansions,
    rewritten_blocks: RewrittenBlocks,
    canonicalize_parameters: bool,
    composite_inputs: Option<AnalysisMap<AnalysisIdentity<ScalarExpr>, OwnedScalarExpr>>,
    reference_sites: Option<AnalysisMap<AnalysisIdentity<ScalarExpr>, ParameterReference>>,
    reference_results: results::SelectedResults,
    reference_inputs: Option<AnalysisMap<AnalysisIdentity<ScalarExpr>, ConvertedInput>>,
    control: OwnedProductionControl,
}

/// Original expression identities for input constants and selected fixed calls, used only while one prepared plan remains in place. No pointer is dereferenced. Analysis borrows the original expressions (including grouping aliases and table-function arguments), so neither repeated text nor CTE analysis order can conflate two inputs.
/// A constant read during analysis and retained in the executable plan.
#[derive(Debug)]
pub(super) struct ConvertedInput {
    pub(super) expression: OwnedScalarExpr,
    /// The conversion read a session setting, the transaction clock or the catalog, so an ordinary message must read the text again instead of reusing the plan.
    pub(super) session_dependent: bool,
}

enum SelectedCall {
    Cast(crate::type_resolution::SelectedCast),
    Routine(Produced<crate::ast::FunctionBinding>),
    Coercion(AnalysisType),
}

pub(super) struct InputConstants(
    AnalysisMap<AnalysisIdentity<ScalarExpr>, ConvertedInput>,
    AnalysisMap<AnalysisIdentity<ScalarExpr>, SelectedCall>,
    AnalysisMap<AnalysisIdentity<ScalarExpr>, super::membership::MembershipAnalysis>,
    collations::CollationInputs,
    results::SelectedResults,
    AnalysisMap<AnalysisIdentity<ScalarExpr>, (AnalysisType, crate::ast::CastContext)>,
    /// Each analyzed call's input collation, recorded on the binding the call keeps.
    AnalysisMap<
        AnalysisIdentity<ScalarExpr>,
        Option<crate::catalog::collations::CollationSelection>,
    >,
    AnalysisMap<
        AnalysisIdentity<Option<crate::ast::FunctionBinding>>,
        Produced<crate::ast::FunctionBinding>,
    >,
    QuerySchemas,
    RowExpansions,
    RewrittenBlocks,
    AnalysisMap<AnalysisIdentity<ScalarExpr>, ParameterReference>,
    /// Stored type names are rebound after successful analysis, in the existing scalar visitor's child-first order.
    bool,
    AnalysisMap<AnalysisIdentity<ScalarExpr>, Produced<crate::ir::BoundSubqueryTest>>,
    FieldExpansions,
);

impl Default for InputConstants {
    fn default() -> Self {
        Self::new(&ProductionControl::uncontrolled())
    }
}

impl InputConstants {
    fn new(control: &ProductionControl<'_>) -> Self {
        Self(
            AnalysisMap::new(control),
            AnalysisMap::new(control),
            AnalysisMap::new(control),
            collations::CollationInputs::new(control),
            results::SelectedResults::new(control),
            AnalysisMap::new(control),
            AnalysisMap::new(control),
            AnalysisMap::new(control),
            QuerySchemas::new(control),
            RowExpansions::new(control),
            RewrittenBlocks::new(control),
            AnalysisMap::new(control),
            false,
            AnalysisMap::new(control),
            FieldExpansions::new(control),
        )
    }
}

/// Qualified stars hold expressions analyzed at their own addresses. Composite
/// stars select fields from the constructor child after its input edits.
pub(super) enum RowSelection {
    Columns(Produced<Vec<OwnedScalarExpr>>),
    Fields(expansion::Names),
}
type RowExpansion = AnalysisVec<(usize, RowSelection)>;
type RowExpansions = AnalysisMap<AnalysisIdentity<ScalarExpr>, RowExpansion>;
mod rewritten_blocks;
mod sources;
use rewritten_blocks::{install_rewritten_block, RewrittenBlocks};

/// A scalar subquery supplies a strong target name even through casts,
/// subscripts, explicit collations or the default branch of a CASE expression.
fn subquery_label<'a>(labels: &'a SubqueryLabels, mut expr: &ScalarExpr) -> Option<&'a str> {
    loop {
        expr = match expr {
            ScalarExpr::ScalarSubquery(_) => {
                return labels
                    .get(&AnalysisIdentity::from(expr))
                    .map(|name| name.as_str())
            }
            ScalarExpr::Cast { expr, .. } | ScalarExpr::Collated { expr, .. } => expr,
            ScalarExpr::Case {
                else_branch: Some(value),
                ..
            } => value,
            ScalarExpr::Func {
                binding: Some(binding),
                args,
                ..
            } if binding
                .dispatch
                .is_some_and(crate::ast::FunctionDispatch::inherits_operand_name) =>
            {
                args.first()?
            }
            _ => return None,
        };
    }
}

type SubqueryLabels = AnalysisMap<AnalysisIdentity<ScalarExpr>, Produced<String>>;
#[derive(Default)]
pub(super) struct QuerySchemas {
    subquery_labels: SubqueryLabels,
    groupings: grouping::GroupingInputs,
    outputs: AnalysisMap<AnalysisIdentity<crate::plan::QueryPlan>, crate::RowSchema>,
    sources: AnalysisMap<AnalysisIdentity<crate::plan::SourcePlan>, crate::RowSchema>,
}

impl QuerySchemas {
    pub(super) fn new(control: &ProductionControl<'_>) -> Self {
        Self {
            groupings: grouping::GroupingInputs::new(control),
            subquery_labels: SubqueryLabels::new(control),
            outputs: AnalysisMap::new(control),
            sources: AnalysisMap::new(control),
        }
    }
    fn apply_query(&mut self, query: &mut crate::plan::QueryPlan) -> Result<(), SQLError> {
        let output = self.outputs.remove(&AnalysisIdentity::from(&*query));
        let source = match &query.root {
            crate::plan::RelationalPlan::QueryBlock(block) => block
                .from
                .as_ref()
                .map(|source| {
                    self.take_source_with_control(source, &ProductionControl::uncontrolled())
                })
                .transpose()?
                .flatten()
                .map(|source| {
                    std::sync::Arc::new(
                        source
                            .into_uncontrolled()
                            .expect("ordinary source metadata"),
                    )
                    .into()
                }),
            _ => None,
        };
        crate::plan::QueryLayoutUpdate { output, source }.install(query);
        Ok(())
    }
}

impl<'a> ParameterTypes<'a> {
    pub(super) fn new(types: &[Option<ColumnType>]) -> Self {
        Self::new_with_control(types, &ProductionControl::uncontrolled())
            .expect("ordinary analysis parameter types")
    }

    pub(super) fn new_with_control(
        types: &[Option<ColumnType>],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::new_with_inputs(types, InputCatalogs::default(), control)
    }

    pub(super) fn with_input_constants(
        types: &[Option<ColumnType>],
        aliases: Option<&'a dyn crate::schema::dependencies::oid_alias::OidAliasInput>,
        enum_labels: Option<&'a dyn crate::expr::enums::EnumLabelCatalog>,
        catalog_inputs: Option<&'a dyn crate::expr::CatalogInputFunctions>,
    ) -> Self {
        Self::with_input_constants_with_control(
            types,
            aliases,
            enum_labels,
            catalog_inputs,
            &ProductionControl::uncontrolled(),
        )
        .expect("ordinary input analysis")
    }

    /// Validation of a text body and execution of the same statement must
    /// install the selected positional inputs before distributing fields.
    pub(super) fn routine_inputs(
        types: &[Option<ColumnType>],
        aliases: &'a dyn crate::schema::dependencies::oid_alias::OidAliasInput,
        routines: &'a dyn crate::routines::RoutineResolution,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut inputs = Self::with_input_constants_with_control(
            types,
            Some(aliases),
            routines.enum_labels(),
            routines.catalog_input_functions(),
            control,
        )?;
        inputs.canonicalize_parameters = true;
        Ok(inputs)
    }

    pub(super) fn with_input_constants_with_control(
        types: &[Option<ColumnType>],
        aliases: Option<&'a dyn crate::schema::dependencies::oid_alias::OidAliasInput>,
        enum_labels: Option<&'a dyn crate::expr::enums::EnumLabelCatalog>,
        catalog_inputs: Option<&'a dyn crate::expr::CatalogInputFunctions>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Ok(Self {
            input_constants: Some(InputConstants::new(control)),
            inputs: InputCatalogs {
                aliases,
                enum_labels,
                catalog_inputs,
            },
            ..Self::new_with_control(types, control)?
        })
    }
}

impl<'a> ParameterTypes<'a, ()> {
    /// Output binding borrows caller parameters and preserves their explicit declarations.
    pub(super) fn fixed(values: &'a [SQLParam]) -> Self {
        Self::fixed_with_control(values, &ProductionControl::uncontrolled())
            .expect("ordinary fixed parameter analysis")
    }

    pub(super) fn fixed_with_control(
        values: &'a [SQLParam],
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Self::fixed_with_inputs(values, (), control)
    }
}

impl<'a, I: LiteralInput> ParameterTypes<'a, I> {
    pub(super) fn with_query_schemas(mut self, layouts: &'a mut QuerySchemas) -> Self {
        self.query_schemas = Some(layouts);
        self
    }

    pub(super) fn fixed_with_inputs(
        values: &'a [SQLParam],
        inputs: I,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        Ok(Self {
            fixed_values: Some(values),
            ..Self::new_with_inputs(&[], inputs, control)?
        })
    }
}

impl<I: LiteralInput> ParameterTypes<'_, I> {
    pub(super) fn take_row_expansion(&mut self, expression: &ScalarExpr) -> RowExpansion {
        self.row_expansions
            .remove(&AnalysisIdentity::from(expression))
            .unwrap_or_else(|| AnalysisVec::new(&self.control()))
    }

    pub(super) fn retain_row_expansion(
        &mut self,
        expression: &ScalarExpr,
        fields: RowExpansion,
    ) -> Result<(), SQLError> {
        if !fields.is_empty() {
            self.row_expansions
                .insert(AnalysisIdentity::from(expression), fields)?;
        }
        Ok(())
    }

    pub(super) fn apply_query_schemas(
        mut self,
        query: &mut crate::plan::QueryPlan,
        routines: &dyn super::RoutineResolution,
        params: &[SQLParam],
    ) -> Result<(), SQLError> {
        let schemas = self.query_schemas.expect("query layout observation");
        query.try_visit_queries_mut(&mut |query| {
            install_rewritten_block(&mut self.rewritten_blocks, query)?;
            schemas.apply_query(query)
        })?;
        schemas.groupings.apply_query(query, routines, params)
    }

    fn query_schemas(&self) -> Option<&QuerySchemas> {
        self.input_constants
            .as_ref()
            .map(|constants| &constants.8)
            .or(self.query_schemas.as_deref())
    }

    fn query_schemas_mut(&mut self) -> Option<&mut QuerySchemas> {
        self.input_constants
            .as_mut()
            .map(|constants| &mut constants.8)
            .or(self.query_schemas.as_deref_mut())
    }

    pub(super) fn retain_source_schema(
        &mut self,
        source: &crate::plan::SourcePlan,
        schema: &crate::RowSchema,
    ) -> Result<(), SQLError> {
        if let Some(schemas) = self.query_schemas_mut() {
            schemas
                .sources
                .insert(AnalysisIdentity::from(source), schema.clone())?;
        }
        Ok(())
    }

    pub(super) fn query_output_schema(
        &self,
        query: &crate::plan::QueryPlan,
    ) -> Option<&crate::RowSchema> {
        self.query_schemas()?
            .outputs
            .get(&AnalysisIdentity::from(query))
    }

    pub(super) fn retain_set_operand_coercions(
        &mut self,
        query: &crate::plan::QueryPlan,
        positions: &[usize],
        output: &super::QueryOutput,
    ) -> Result<(), SQLError> {
        if positions.is_empty() {
            return Ok(());
        }
        let owner = self.control.clone();
        let control = owner.control();
        let Some(schema) = self
            .query_schemas_mut()
            .and_then(|schemas| schemas.outputs.get_mut(&AnalysisIdentity::from(query)))
        else {
            return Ok(());
        };
        let original = schema.clone();
        let mut types = AnalysisVec::new(&control);
        types.reserve(original.len(), &control)?;
        for index in 0..original.len() {
            types.push(
                if positions.contains(&index) {
                    output.types[index]
                        .ty
                        .as_deref()
                        .map(|ty| ty.without_type_modifiers_with_control(&control))
                        .transpose()?
                } else {
                    None
                },
                &control,
            )?;
        }
        *schema = crate::RowSchema::with_output_metadata_with_control(
            None,
            original.columns().iter().enumerate().map(|(index, name)| {
                let (ty, collation) = if positions.contains(&index) {
                    let value = &output.types[index];
                    (
                        types[index].as_deref(),
                        value
                            .ty
                            .as_deref()
                            .filter(|ty| crate::schema::composites::type_is_collatable(ty))
                            .map(|ty| {
                                u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(
                                    ty,
                                ))
                                .expect("selected collation is an OID")
                            }),
                    )
                } else {
                    (
                        original.column_type(index),
                        original.column_collation(index),
                    )
                };
                (
                    name.as_str(),
                    ty,
                    collation,
                    original.record_metadata(index).cloned(),
                )
            }),
            false,
            &control,
        )?;
        Ok(())
    }

    pub(super) fn retain_subquery_label(
        &mut self,
        expr: &ScalarExpr,
        name: &str,
    ) -> Result<(), SQLError> {
        let control = self.control.clone();
        self.subquery_labels
            .insert_if_missing(AnalysisIdentity::from(expr), || {
                Ok(control.control().copy_text(name)?)
            })
    }

    pub(super) fn subquery_label(&self, expr: &ScalarExpr) -> Option<&str> {
        subquery_label(&self.subquery_labels, expr)
    }

    pub(super) fn retain_query_output(
        &mut self,
        query: &crate::plan::QueryPlan,
        output: &super::QueryOutput,
    ) -> Result<(), SQLError> {
        let owner = self.control.clone();
        if let Some(schemas) = self.query_schemas_mut() {
            schemas.outputs.insert(
                AnalysisIdentity::from(query),
                output.schema(&owner.control())?,
            )?;
        }
        Ok(())
    }

    pub(super) fn retain_input_coercion(
        &mut self,
        expression: &ScalarExpr,
        target: AnalysisType,
    ) -> Result<(), SQLError> {
        self.retain_coercion(expression, target, crate::ast::CastContext::Implicit)
    }

    pub(super) fn retain_coercion(
        &mut self,
        expression: &ScalarExpr,
        target: AnalysisType,
        context: crate::ast::CastContext,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants
                .5
                .insert(AnalysisIdentity::from(expression), (target, context))?;
        }
        Ok(())
    }

    pub(super) fn retain_result_metadata(mut self) -> Self {
        if let Some(constants) = &mut self.input_constants {
            constants.4.enabled = true;
        }
        self
    }

    pub(super) fn retain_result_metadata_for(
        &mut self,
        expression: &ScalarExpr,
        value: &ExpressionType,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants.4.record(expression, value)?;
        }
        Ok(())
    }

    pub(super) fn take_literal(
        &mut self,
        expression: &ScalarExpr,
    ) -> Result<Option<ConvertedInput>, SQLError> {
        let control = self.control.clone();
        let Some(constants) = self.input_constants.as_mut() else {
            return Ok(None);
        };
        self.clause_inputs
            .take_literal(expression, &mut constants.0, &control.control())
    }

    pub(super) fn retain_collation(
        &mut self,
        expression: &ScalarExpr,
        value: &mut ExpressionType,
        oid: u32,
    ) -> Result<(), SQLError> {
        let origin = AnalysisIdentity::from(expression);
        self.clause_inputs.select(
            origin,
            value.collation,
            oid,
            (value.derivation, value.initial_collation),
        )?;
        value.collation = Some(origin);
        value.derivation = value.derivation.explicit(i64::from(oid));
        value.initial_collation = oid;
        Ok(())
    }

    pub(super) fn peel_pseudo_input_collation(
        &mut self,
        operand: &ScalarExpr,
        value: &mut ExpressionType,
        target: &ColumnType,
    ) -> Result<(), SQLError> {
        if let Some(origin) = value
            .collation
            .filter(|origin| *origin == AnalysisIdentity::from(operand))
        {
            (value.derivation, value.initial_collation) =
                self.clause_inputs.coerce(origin, target)?;
            value.collation = None;
        }
        Ok(())
    }

    pub(super) fn retain_membership(
        &mut self,
        expression: &ScalarExpr,
        analysis: super::membership::MembershipAnalysis,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants
                .2
                .insert(AnalysisIdentity::from(expression), analysis)?;
        }
        Ok(())
    }

    fn new_with_inputs(
        types: &[Option<ColumnType>],
        inputs: I,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let mut admitted = AnalysisVec::new(control);
        admitted.reserve(types.len(), control)?;
        for ty in types {
            admitted.push(
                ty.as_ref()
                    .map(|ty| ty.clone_with_control(control))
                    .transpose()?,
                control,
            )?;
        }
        Ok(Self {
            types: admitted,
            fixed_values: None,
            occurrences: AnalysisVec::new(control),
            input_constants: None,
            clause_inputs: collations::CollationInputs::new(control),
            collations: super::collations::PendingCollations::new(control),
            inputs,
            stored_literal_syntax: false,
            call_collations: None,
            completed_scalar_input: None,
            query_schemas: None,
            subquery_labels: SubqueryLabels::new(control),
            row_expansions: RowExpansions::new(control),
            field_expansions: FieldExpansions::new(control),
            rewritten_blocks: RewrittenBlocks::new(control),
            canonicalize_parameters: false,
            composite_inputs: None,
            reference_sites: None,
            reference_results: results::SelectedResults::new(control),
            reference_inputs: None,
            control: control.capture(),
        })
    }

    pub(super) fn observe_written_type(&mut self, expression: &ScalarExpr) {
        if self.stored_literal_syntax && expression.written_type_name().is_some() {
            self.input_constants
                .as_mut()
                .expect("stored literal input selection")
                .12 = true;
        }
    }

    pub(super) fn control(&self) -> ProductionControl<'_> {
        self.control.control()
    }

    pub(super) fn with_reference_retention(mut self) -> Self {
        self.reference_sites = Some(AnalysisMap::new(&self.control()));
        self.reference_inputs = Some(AnalysisMap::new(&self.control()));
        self
    }

    pub(super) fn take_reference_constants(&mut self) -> InputConstants {
        let mut references = InputConstants::new(&self.control());
        references.0 = self
            .reference_inputs
            .take()
            .expect("reference input observation mode");
        references.4 = std::mem::take(&mut self.reference_results);
        references.9 = std::mem::take(&mut self.row_expansions);
        references.10 = std::mem::take(&mut self.rewritten_blocks);
        references.14 = std::mem::take(&mut self.field_expansions);
        references.11 = self
            .reference_sites
            .take()
            .expect("named reference observation mode");
        references
    }

    pub(super) fn with_composite_retention(mut self) -> Self {
        self.composite_inputs = Some(AnalysisMap::new(&self.control()));
        self
    }

    pub(super) fn retains_composite_inputs(&self) -> bool {
        self.composite_inputs.is_some()
    }

    pub(super) fn retain_composite_input(
        &mut self,
        expression: &ScalarExpr,
        replacement: OwnedScalarExpr,
    ) -> Result<(), SQLError> {
        self.composite_inputs
            .as_mut()
            .expect("composite observation mode")
            .insert(AnalysisIdentity::from(expression), replacement)?;
        Ok(())
    }

    pub(super) fn take_composite_inputs(
        &mut self,
    ) -> AnalysisMap<AnalysisIdentity<ScalarExpr>, OwnedScalarExpr> {
        self.composite_inputs
            .take()
            .expect("composite observation mode")
    }

    pub(super) fn named_reference(
        &mut self,
        expression: &ScalarExpr,
        selected: ParameterReference,
        scope: &crate::binding::SchemaScope,
    ) -> Result<ExpressionType, SQLError> {
        let mut value = self.reference(selected.number())?;
        let input_collation = scope
            .routine_parameters
            .as_ref()
            .and_then(|scope| scope.input_collation);
        let collated = input_collation.filter(|_| {
            value
                .ty
                .as_deref()
                .is_some_and(crate::schema::composites::type_is_collatable)
        });
        if let Some(oid) = collated {
            value.derivation = Derivation::implicit(i64::from(oid));
            value.initial_collation = oid;
        }
        let identity = AnalysisIdentity::from(expression);
        if let Some(sites) = &mut self.reference_sites {
            sites.insert(identity, selected)?;
            if collated.is_some() {
                self.reference_results.record_selected(expression, &value)?;
            }
        }
        if self.canonicalize_parameters {
            if let Some(constants) = &mut self.input_constants {
                constants.11.insert(identity, selected)?;
                if collated.is_some() {
                    constants.4.record_selected(expression, &value)?;
                }
            }
        }
        Ok(value)
    }

    pub(super) fn with_stored_inputs(mut self, stored_literal_syntax: bool) -> Self {
        self.stored_literal_syntax = stored_literal_syntax;
        self.input_constants = Some(InputConstants::new(&self.control()));
        self
    }

    pub(super) fn retain_stored_reference(
        &mut self,
        expression: &ScalarExpr,
        column: crate::ast::InternalColumnRef,
    ) -> Result<(), SQLError> {
        let owner = self.control.clone();
        let control = owner.control();
        if let Some(constants) = &mut self.input_constants {
            constants.0.insert(
                AnalysisIdentity::from(expression),
                ConvertedInput {
                    expression: ScalarExpr::InternalColumn(column).copy_for_rewrite(&control)?,
                    session_dependent: false,
                },
            )?;
        } else if let Some(references) = &mut self.reference_inputs {
            references.insert(
                AnalysisIdentity::from(expression),
                ConvertedInput {
                    expression: ScalarExpr::InternalColumn(column).copy_for_rewrite(&control)?,
                    session_dependent: false,
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn retain_stored_expansion(
        &mut self,
        expression: &ScalarExpr,
        replacement: OwnedScalarExpr,
    ) -> Result<(), SQLError> {
        self.reference_inputs
            .as_mut()
            .expect("stored reference observation mode")
            .insert(
                AnalysisIdentity::from(expression),
                ConvertedInput {
                    expression: replacement,
                    session_dependent: false,
                },
            )?;
        Ok(())
    }

    /// Fixed output binding can describe a subtree after ordered statement analysis, without its enclosing SQL clause.
    pub(super) fn is_output_binding(&self) -> bool {
        self.fixed_values.is_some()
    }

    pub(super) fn retain_type_call(
        &mut self,
        expression: &ScalarExpr,
        target: AnalysisType,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants.1.insert(
                AnalysisIdentity::from(expression),
                SelectedCall::Coercion(target),
            )?;
        }
        Ok(())
    }

    /// Keep the declaration selected by analysis on the original call, without
    /// copying its arguments or repeating type inference before optimization.
    pub(super) fn retain_cast(
        &mut self,
        expression: &ScalarExpr,
        cast: crate::type_resolution::SelectedCast,
    ) -> Result<(), SQLError> {
        if let Some(calls) = &mut self.call_collations {
            calls.record_observer(expression, &cast.binding)?;
        }
        if let Some(constants) = &mut self.input_constants {
            constants
                .1
                .insert(AnalysisIdentity::from(expression), SelectedCall::Cast(cast))?;
        }
        Ok(())
    }

    pub(super) fn retain_call(
        &mut self,
        expression: &ScalarExpr,
        selected: &crate::ast::FunctionBinding,
    ) -> Result<(), SQLError> {
        let owner = self.control.clone();
        let control = owner.control();
        if let Some(calls) = &mut self.call_collations {
            calls.record_observer(expression, selected)?;
        }
        if !selected.builtin
            || selected.has_selected_operator()
            || selected
                .dispatch
                .and_then(crate::ast::FunctionDispatch::fixed_procedure_oid)
                .is_some()
            || crate::fixed_builtin_return_type_with_control(selected, &control)?.is_some()
            || matches!(
                selected.dispatch,
                Some(
                    crate::ast::FunctionDispatch::ArraySlicesWithBounds(_)
                        | crate::ast::FunctionDispatch::JSONExtractPath { .. }
                        | crate::ast::FunctionDispatch::TextOutput(_)
                )
            )
            || selected
                .dispatch
                .is_some_and(crate::ast::FunctionDispatch::is_concatenation)
        {
            if let Some(constants) = &mut self.input_constants {
                constants.1.insert(
                    AnalysisIdentity::from(expression),
                    SelectedCall::Routine(selected.clone_with_control(&control)?),
                )?;
            }
        }
        Ok(())
    }

    /// Keep the FROM call's selected identity and invocation for planning without resolving it again outside its row scope.
    pub(super) fn retain_source_binding(
        &mut self,
        original: AnalysisIdentity<Option<crate::ast::FunctionBinding>>,
        selected: Produced<crate::ast::FunctionBinding>,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants.7.insert(original, selected)?;
        }
        Ok(())
    }

    pub(super) fn retain_subquery_test(
        &mut self,
        expression: &ScalarExpr,
        test: Produced<crate::ir::BoundSubqueryTest>,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants
                .13
                .insert(AnalysisIdentity::from(expression), test)?;
        }
        Ok(())
    }

    /// Record a call's input collation on whichever binding the call keeps after analysis.
    pub(super) fn retain_input_collation(
        &mut self,
        expression: &ScalarExpr,
        collation: Option<crate::catalog::collations::CollationSelection>,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants
                .6
                .insert(AnalysisIdentity::from(expression), collation)?;
        } else if let Some(calls) = &mut self.call_collations {
            calls.record(expression, collation)?;
        }
        Ok(())
    }

    /// Keep a built-in selected by name on a call that had no binding, so its input collation reaches execution.
    pub(super) fn retain_builtin_selection(
        &mut self,
        expression: &ScalarExpr,
        selected: Produced<crate::ast::FunctionBinding>,
    ) -> Result<(), SQLError> {
        if let Some(constants) = &mut self.input_constants {
            constants.1.insert(
                AnalysisIdentity::from(expression),
                SelectedCall::Routine(selected),
            )?;
        } else if let Some(calls) = &mut self.call_collations {
            calls.record_builtin(expression, selected)?;
        }
        Ok(())
    }

    /// Record only the input collations of calls in an expression whose routines are already bound.
    pub(super) fn with_call_collations(mut self) -> Self {
        self.call_collations = Some(CallCollations::new(&self.control()));
        self
    }

    pub(super) fn take_call_collations(&mut self) -> CallCollations {
        self.call_collations.take().unwrap_or_default()
    }

    pub(super) fn take_input_constants(&mut self) -> InputConstants {
        let mut constants = self
            .input_constants
            .take()
            .map(|mut retained| {
                std::mem::swap(&mut retained.3, &mut self.clause_inputs);
                retained
            })
            .unwrap_or_default();
        constants.8.subquery_labels = std::mem::take(&mut self.subquery_labels);
        constants.9 = std::mem::take(&mut self.row_expansions);
        constants.10 = std::mem::take(&mut self.rewritten_blocks);
        constants.14 = std::mem::take(&mut self.field_expansions);
        constants
    }

    pub(super) fn reference(&mut self, number: usize) -> Result<ExpressionType, SQLError> {
        let count = self.fixed_values.map_or(self.types.len(), <[_]>::len);
        let index = number
            .checked_sub(1)
            .filter(|index| *index < count)
            .ok_or_else(|| error("42P02", format!("there is no parameter ${number}")))?;
        if let Some(values) = self.fixed_values {
            let parameter = ScalarExpr::Param(number);
            let control = self.control();
            let ty = crate::scalar_type_with_control(
                &parameter,
                &crate::RowSchema::empty_with_control(&control)?,
                values,
                &control,
            )?;
            let ty = if crate::type_resolution::effective_overload_argument_type_ref_with_params(
                &parameter,
                ty.as_deref(),
                values,
            )
            .is_some()
            {
                ty
            } else {
                None
            };
            let mut value = ExpressionType::resolved_produced(ty, &control)?;
            value.initial_collation =
                u32::try_from(value.derivation.oid()).expect("parameter collation OID");
            value.unknown = UnknownOrigin::Parameter;
            return Ok(value);
        }
        let control = self.control.control();
        let ty = self.types[index]
            .as_deref()
            .map(|ty| ty.clone_with_control(&control))
            .transpose()?;
        let occurrence = self.occurrences.len();
        self.occurrences.push(
            (
                index,
                self.types[index]
                    .as_deref()
                    .map(|ty| ty.clone_with_control(&control))
                    .transpose()?,
            ),
            &control,
        )?;
        let mut value = ExpressionType {
            occurrence: Some(occurrence),
            unknown: UnknownOrigin::Parameter,
            ..ExpressionType::resolved_produced(ty, &control)?
        };
        value.initial_collation =
            u32::try_from(value.derivation.oid()).expect("type collation OID");
        Ok(value)
    }

    pub(super) fn coerce_unknown(
        &mut self,
        expression: &mut ExpressionType,
        target: &ColumnType,
    ) -> Result<(), SQLError> {
        if !expression.is_sql_unknown() {
            return Ok(());
        }
        if expression.unknown == UnknownOrigin::NonConstant {
            return Err(crate::type_resolution::field_selection::unknown_conversion_error(target));
        }
        if expression.unknown == UnknownOrigin::Literal && matches!(target, ColumnType::Shell(_)) {
            return Err(crate::expr::shell_input_error());
        }
        if let Some((origin, text)) = expression.literal.take() {
            self.read_literal(origin, text, target)?;
        }
        let control_owner = self.control.clone();
        let control = control_owner.control();
        let target = target.without_type_modifiers_with_control(&control)?;
        if let Some(origin) = expression.collation {
            self.clause_inputs.coerce(origin, &target)?;
        }
        if let Some(occurrence) = expression.occurrence {
            let (index, observed) = &mut self.occurrences[occurrence];
            if self.types[*index]
                .as_deref()
                .is_some_and(|ty| *ty != *target)
            {
                return Err(error(
                    "42P08",
                    format!("inconsistent types deduced for parameter ${}", *index + 1),
                ));
            }
            self.types[*index] = Some(target.clone_with_control(&control)?);
            *observed = Some(target.clone_with_control(&control)?);
        }
        expression.derivation =
            expression
                .derivation
                .result(crate::catalog::type_metadata::pg_type_collation_oid(
                    &target,
                ));
        expression.replace_type(Some(target), &control)?;
        expression.initial_collation =
            u32::try_from(expression.derivation.oid()).expect("coerced collation OID");
        Ok(())
    }

    pub(super) fn values(&self) -> Result<AnalysisParameters<'_>, SQLError> {
        if let Some(values) = self.fixed_values {
            return Ok(AnalysisParameters::Borrowed(values));
        }
        let control = self.control();
        let mut output = ProductionVec::new(control);
        output.reserve(self.types.len())?;
        for ty in &self.types {
            let (parameter, memory) = match ty {
                Some(ty) => {
                    let (ty, memory) = ty.clone_with_control(&control)?.into_parts();
                    (SQLParam::typed_scalar(Value::Null, ty), memory)
                }
                None => (SQLParam::Scalar(Value::Null), control.empty_reservation()),
            };
            output.push_produced(control.finish(parameter, memory)?)?;
        }
        Ok(AnalysisParameters::Owned(output.finish()?))
    }
}

pub(super) enum AnalysisParameters<'a> {
    Borrowed(&'a [SQLParam]),
    Owned(Produced<Vec<SQLParam>>),
}

impl std::ops::Deref for AnalysisParameters<'_> {
    type Target = [SQLParam];
    fn deref(&self) -> &[SQLParam] {
        match self {
            Self::Borrowed(values) => values,
            Self::Owned(values) => values,
        }
    }
}

pub(super) fn error(sqlstate: &str, message: String) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message,
    }
}

/// An ordinary message must reread catalog-dependent input and temporal input whose value changes with the session settings or transaction clock.
fn input_reads_session(
    input: &Value,
    input_type: &ColumnType,
    name: &str,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    if crate::expr::requires_domain_array_input(input_type)
        || matches!(input_type, ColumnType::Composite(_))
    {
        return Ok(true);
    }
    if crate::type_resolution::cast_volatility_with_control(&ColumnType::Text, input_type, control)?
        == crate::ast::FunctionVolatility::Immutable
    {
        return Ok(false);
    }
    Ok(!crate::expr::text_input_is_session_independent(
        input, input_type, name, value, control,
    )?)
}

#[cfg(test)]
mod tests;

impl InputConstants {
    pub(super) fn parameter_references(
        &self,
    ) -> &AnalysisMap<AnalysisIdentity<ScalarExpr>, ParameterReference> {
        &self.11
    }
}
