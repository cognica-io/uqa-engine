//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Describe the executable join tree. All source slots follow the SQL tree's
//! preorder, including when the build input is physically visited second.

use super::{
    prepare_query_block, CTEScope, DirectRange, DirectTable, QueryBlockPlan, SQLError, SQLParam,
    ScalarExpr, SourceContext, SourcePlan,
};
use crate::catalog::projection::ScanExpressions;
use crate::query::table_read::ScanIndex;
use uqa_core::memory::{Produced, ProductionControl, ProductionSmallVec, ProductionVec};
use uqa_sql::{
    ast::BinaryOp,
    explain::ExplainSettings,
    plan::{source_projection::QualifierFilters, JoinExecutionStrategy},
    result::explain::{JoinAccess, JoinField, JoinInput, RelationScan, ScanAccess, ScanTargets},
};

struct Source<'a> {
    source: &'a SourcePlan,
    table: Option<DirectTable<'a>>,
    parent: Option<usize>,
    children: [usize; 2],
    end: usize,
}

struct Inputs<'q, 'c> {
    sources: Sources<'q, 'c>,
    expressions: ScanExpressions<'q>,
    types: &'q dyn uqa_sql::FunctionTypeResolver,
    params: &'q [SQLParam],
    catalog: &'q crate::catalog::CatalogReadView,
    filters: Option<QualifierFilters>,
    block: &'q QueryBlockPlan,
    verbose: bool,
    control: ProductionControl<'c>,
}

pub(super) fn describe<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    block: &QueryBlockPlan,
    source: &SourcePlan,
    params: &[SQLParam],
    ctes: &mut CTEScope<S>,
    settings: &ExplainSettings,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Vec<JoinInput>>>, SQLError> {
    if !block.is_plain_projection()
        || !block.subqueries.is_empty()
        || !matches!(source,SourcePlan::Join{strategy,..} if *strategy!=JoinExecutionStrategy::Auto)
    {
        return Ok(None);
    }
    let mut scope = ctes.enter_query_block_with_control(block, control)?;
    let bound = prepare_query_block(
        context.ctes.routines,
        block,
        params,
        &mut scope,
        None,
        control,
    )?;
    let block = &bound.block;
    let Some(source) = block.from.as_ref() else {
        return Ok(None);
    };
    let filters = context.planning.qualifier_filters(block, source, &scope)?;
    if context
        .planning
        .residual_filter(block, source, filters.as_ref(), &scope)?
        .is_some()
    {
        return Ok(None);
    }
    let catalog = scope.catalog_read_view()?;
    let resolution = scope.relation_name_resolution()?;
    let schema =
        uqa_sql::binding::query_expression_schema_with_control(&bound.schema, None, control)?;
    let Some(sources) = collect_sources(
        context,
        block,
        source,
        &scope,
        &catalog,
        &resolution,
        control,
    )?
    else {
        return Ok(None);
    };
    let inputs = Inputs {
        sources,
        catalog: &catalog,
        types: context.types,
        params,
        block,
        filters,
        verbose: settings.verbose,
        control: *control,
        expressions: ScanExpressions::joined(
            context.ctes.functions,
            &catalog,
            &resolution,
            &schema,
            source,
        )?,
    };
    inputs.plan(context.scans.tables)
}

type Sources<'q, 'c> = ProductionSmallVec<'c, [Source<'q>; 0]>;

fn collect_sources<'q, 'c, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    block: &'q QueryBlockPlan,
    source: &'q SourcePlan,
    scope: &CTEScope<S>,
    catalog: &'q crate::catalog::CatalogReadView,
    resolution: &uqa_sql::catalog::resolution::RelationNameResolution,
    control: &ProductionControl<'c>,
) -> Result<Option<Sources<'q, 'c>>, SQLError> {
    let mut sources = ProductionSmallVec::<[Source<'_>; 0]>::new(*control);
    let mut pending =
        ProductionSmallVec::<[(&SourcePlan, Option<(usize, usize)>); 8]>::new(*control);
    pending.push((source, None))?;
    while let Some((current, parent)) = pending.pop() {
        control.check()?;
        let number = sources.len();
        if let Some((index, slot)) = parent {
            sources[index].children[slot] = number;
        }
        let table = match current {
            SourcePlan::Join {
                left,
                right,
                strategy,
                on: Some(_),
                alias: None,
                using: None,
                natural: false,
                lateral: false,
                ..
            } if *strategy != JoinExecutionStrategy::Auto => {
                pending.push((right, Some((number, 1))))?;
                pending.push((left, Some((number, 0))))?;
                None
            }
            SourcePlan::Table {
                executable_query: None,
                bound_columns: None,
                ..
            } => {
                let Some(range) = DirectRange::from_source(current, scope) else {
                    return Ok(None);
                };
                let Some((table, _)) =
                    range.local_table(context, block, scope, catalog, resolution)?
                else {
                    return Ok(None);
                };
                if table.schemaless() {
                    return Ok(None);
                }
                Some(table)
            }
            _ => return Ok(None),
        };
        sources.push(Source {
            source: current,
            parent: parent.map(|v| v.0),
            children: [0; 2],
            table,
            end: number + 1,
        })?;
    }
    for slot in (1..sources.len()).rev() {
        if let Some(parent) = sources[slot].parent {
            sources[parent].end = sources[parent].end.max(sources[slot].end);
        }
    }
    Ok(Some(sources))
}

impl Inputs<'_, '_> {
    fn field(&self, expr: &ScalarExpr) -> Option<JoinField> {
        let (qualifier, column) = match expr {
            ScalarExpr::Column(name) => (None, name.as_str()),
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                (Some(qualifier.as_str()), column.as_str())
            }
            _ => return None,
        };
        self.sources.iter().enumerate().find_map(|(source, input)| {
            let table = input.table.as_ref()?;
            if qualifier.is_some_and(|q| q != table.qualifier) {
                return None;
            }
            let attribute = table
                .definition
                .columns
                .iter()
                .position(|c| c.name == column)?;
            Some(JoinField { source, attribute })
        })
    }

    fn table(&self, field: JoinField) -> &DirectTable<'_> {
        self.sources[field.source]
            .table
            .as_ref()
            .expect("bound join field")
    }

    fn unique(&self, field: JoinField) -> Result<bool, SQLError> {
        self.table(field)
            .unique_column(field.attribute, self.catalog)
    }

    fn column(&self, field: JoinField) -> String {
        let table = self.table(field);
        self.expressions.joined_column(
            table.qualifier,
            &table.definition.columns[field.attribute].name,
        )
    }

    fn local_predicate(&self, table: &DirectTable<'_>) -> Option<&ScalarExpr> {
        let [filter] = self.filters.as_ref()?.get(table.qualifier)? else {
            return None;
        };
        Some(filter)
    }

    fn local_key(&self, table: &DirectTable<'_>) -> Result<Option<usize>, SQLError> {
        use uqa_sql::catalog::index::lookup::EqualityDomain;
        let Some((field, operand)) = self
            .local_predicate(table)
            .and_then(EqualityDomain::input_equality)
        else {
            return Ok(None);
        };
        let name = match field {
            ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. } => {
                column.as_str()
            }
            _ => return Ok(None),
        };
        let Some((slot, column)) = table
            .definition
            .columns
            .iter()
            .enumerate()
            .find(|(_, c)| c.name == name)
        else {
            return Ok(None);
        };
        let Some(domain) = EqualityDomain::of(&column.ty, column.collation_oid) else {
            return Ok(None);
        };
        Ok(domain
            .accepts_input(operand, self.params, &self.control)?
            .then_some(slot))
    }

    fn output(&self, fields: &[JoinField]) -> Result<Option<Produced<Vec<String>>>, SQLError> {
        if !self.verbose {
            return Ok(None);
        }
        let mut names = ProductionVec::new(self.control);
        names.reserve(fields.len())?;
        for field in fields {
            names.push_produced(self.control.copy_text(&self.column(*field))?)?;
        }
        Ok(Some(names.finish()?))
    }

    fn keys(&self, slot: usize) -> Option<[JoinField; 2]> {
        let source = &self.sources[slot];
        let SourcePlan::Join {
            on: Some(ScalarExpr::Binary { op, lhs, rhs }),
            ..
        } = source.source
        else {
            return None;
        };
        if op.uncollated() != BinaryOp::Equal {
            return None;
        }
        let mut fields = [self.field(lhs)?, self.field(rhs)?];
        let right = source.children[1];
        if fields[0].source >= right {
            fields.swap(0, 1);
        }
        (fields[0].source > slot
            && fields[0].source < right
            && fields[1].source >= right
            && fields[1].source < source.end)
            .then_some(fields)
    }

    fn condition(
        &self,
        slot: usize,
        first: Option<JoinField>,
        local: Option<&str>,
    ) -> Result<Produced<String>, SQLError> {
        let SourcePlan::Join {
            on: Some(ScalarExpr::Binary { op, lhs, rhs }),
            ..
        } = self.sources[slot].source
        else {
            return Err(SQLError::Internal(
                "missing equality on selected join".into(),
            ));
        };
        let (a, b) = if first.is_none() || self.field(lhs) == first {
            (lhs, rhs)
        } else {
            (rhs, lhs)
        };
        Ok(self
            .control
            .copy_text(&self.expressions.join_condition(*op, a, b, local)?)?)
    }

    fn layout(
        &self,
        slot: usize,
        inputs: &[JoinInput],
    ) -> Result<Option<Produced<Vec<JoinField>>>, SQLError> {
        let source = &self.sources[slot];
        let mut fields = ProductionVec::new(self.control);
        if let Some(parent) = source.parent {
            let Some(keys) = self.keys(parent) else {
                return Ok(None);
            };
            let key = keys[usize::from(slot == self.sources[parent].children[1])];
            for field in inputs[parent].layout.iter().copied().chain([key]) {
                if (slot..source.end).contains(&field.source) && !fields.contains(&field) {
                    fields.push_copy(field)?;
                }
            }
            fields
                .as_mut_slice()
                .sort_unstable_by_key(|field| (field.source, field.attribute));
        } else {
            for item in &self.block.projections {
                self.control.check()?;
                match &item.expr {
                    ScalarExpr::Star | ScalarExpr::QualifiedStar(_) => {
                        for (number, input) in self.sources.iter().enumerate() {
                            if let Some(table) = input.table.as_ref().filter(|table| {
                                item.expr
                                    .reference_qualifier()
                                    .is_none_or(|q| q == table.qualifier)
                            }) {
                                for attribute in 0..table.definition.columns.len() {
                                    fields.push_copy(JoinField {
                                        source: number,
                                        attribute,
                                    })?;
                                }
                            }
                        }
                    }
                    _ => {
                        let Some(field) =
                            self.field(self.expressions.target_expression(&item.expr))
                        else {
                            return Ok(None);
                        };
                        fields.push_copy(field)?;
                    }
                }
            }
        }
        Ok(Some(fields.finish()?))
    }

    fn comparison_strategy(
        &self,
        strategy: JoinExecutionStrategy,
        keys: [JoinField; 2],
    ) -> Result<JoinExecutionStrategy, SQLError> {
        if strategy.hash_build_left().is_none()
            && !matches!(strategy, JoinExecutionStrategy::Merge { .. })
        {
            return Ok(strategy);
        }
        let [left, right] =
            keys.map(|field| &self.table(field).definition.columns[field.attribute].ty);
        let mut support = uqa_sql::type_resolution::ComparisonKeySupport::default();
        support.include_equality_operands_with_control(left, right, self.types, &self.control)?;
        Ok(if support.hashing {
            strategy
        } else {
            JoinExecutionStrategy::NestedLoop {
                unique_column: None,
            }
        })
    }

    fn join(&self, slot: usize, layout: &[JoinField]) -> Result<Option<JoinAccess>, SQLError> {
        let input = &self.sources[slot];
        let SourcePlan::Join { kind, strategy, .. } = input.source else {
            return Ok(None);
        };
        let Some(keys) = self.keys(slot) else {
            return Ok(None);
        };
        let candidate = super::resolve_join_strategy(*strategy, |attribute, ordered| {
            let Some(table) = &self.sources[input.children[1]].table else {
                return Ok(false);
            };
            table.supports_join_key(attribute, ordered, self.catalog)
        })?;
        let strategy = &self.comparison_strategy(candidate, keys)?;
        let build_left = strategy.inner_is_left();
        let build = usize::from(!build_left);
        let outer = input.children[1 - build];
        let inner = input.children[build];
        let key = keys[build];
        let mut unique = false;
        if let Some(table) = &self.sources[inner].table {
            unique = self.unique(key)?;
            if let Some(attribute) = self.local_key(table)? {
                unique |= self.unique(JoinField {
                    source: inner,
                    attribute,
                })?;
            }
        }
        let condition = match strategy {
            JoinExecutionStrategy::NestedLoop { .. } => {
                let first =
                    (*kind == uqa_sql::ast::JoinKind::Inner && unique).then_some(keys[build]);
                Some(self.condition(slot, first, None)?)
            }
            JoinExecutionStrategy::Hash
            | JoinExecutionStrategy::HashBuildLeft
            | JoinExecutionStrategy::Merge { .. } => {
                Some(self.condition(slot, Some(keys[1 - build]), None)?)
            }
            JoinExecutionStrategy::Auto | JoinExecutionStrategy::IndexNestedLoop { .. } => None,
        };
        Ok(Some(JoinAccess::Join {
            kind: kind.probe_kind(build_left),
            strategy: *strategy,
            outer,
            inner,
            inner_unique: unique,
            sort_key: matches!(strategy, JoinExecutionStrategy::Merge { .. })
                .then(|| self.control.copy_text(&self.column(key)))
                .transpose()?,
            condition,
            output: self.output(layout)?,
        }))
    }

    fn scan_access(
        &self,
        reads: &dyn crate::query::table_read::QueryTableAccess,
        table: &DirectTable<'_>,
        key: Option<usize>,
        ordered: bool,
    ) -> Result<Option<ScanAccess>, SQLError> {
        let access = if let Some(attribute) = key {
            let field = &table.definition.columns[attribute].name;
            let Some(index) = reads.index_projection(
                &table.canonical,
                table.definition,
                ScanIndex::Field(field),
                &[],
                &self.control,
            )?
            else {
                return Ok(None);
            };
            ScanAccess::Index {
                name: index.name,
                index_only: false,
                ordered,
                direction: crate::PhysicalScanDirection::default(),
            }
        } else {
            ScanAccess::Sequential
        };
        Ok(Some(access))
    }

    fn scan_targets(
        &self,
        table: &DirectTable<'_>,
        slot: usize,
        layout: &[JoinField],
        project: bool,
    ) -> Result<Option<ScanTargets>, SQLError> {
        let targets = if self.verbose {
            let mut targets = ProductionVec::new(self.control);
            for attribute in 0..table.definition.columns.len() {
                let field = JoinField {
                    source: slot,
                    attribute,
                };
                if !project || layout.contains(&field) {
                    targets.push_produced(self.control.copy_text(&self.column(field))?)?;
                }
            }
            Some(ScanTargets {
                output: targets.finish()?,
                input: None,
            })
        } else {
            None
        };
        Ok(targets)
    }

    fn relation(
        &self,
        reads: &dyn crate::query::table_read::QueryTableAccess,
        slot: usize,
        layout: &[JoinField],
        inputs: &[JoinInput],
    ) -> Result<Option<JoinAccess>, SQLError> {
        let source = &self.sources[slot];
        let (Some(table), Some(parent)) = (&source.table, source.parent) else {
            return Ok(None);
        };
        let JoinAccess::Join {
            strategy, inner, ..
        } = &inputs[parent].access
        else {
            return Ok(None);
        };
        let mut key = match strategy {
            JoinExecutionStrategy::Merge { ordered_column } if slot != *inner => {
                Some(usize::from(*ordered_column))
            }
            _ => None,
        };
        let ordered = key.is_some();
        let mut condition = None;
        let parameter =
            slot == *inner && matches!(strategy, JoinExecutionStrategy::IndexNestedLoop { .. });
        if parameter {
            let Some([_, field]) = self.keys(parent) else {
                return Ok(None);
            };
            key = Some(field.attribute);
            condition = Some(self.condition(
                parent,
                Some(field),
                (!self.verbose).then_some(table.qualifier),
            )?);
        }
        let mut filter = None;
        if let Some(filters) = self
            .filters
            .as_ref()
            .filter(|f| f.get(table.qualifier).is_some())
        {
            let Some(term) = self.local_predicate(table) else {
                return Ok(None);
            };
            let probe = match self.local_key(table)? {
                Some(attribute)
                    if !parameter
                        && !ordered
                        && !filters.uses_sequential_scan(table.qualifier)
                        && table.unique_column(attribute, self.catalog)? =>
                {
                    Some(attribute)
                }
                _ => None,
            };
            let text = self.control.copy_text(&self.expressions.local_predicate(
                self.block,
                table.qualifier,
                term,
                self.verbose,
                probe.is_some(),
            )?)?;
            if let Some(attribute) = probe {
                condition = Some(text);
                key = Some(attribute);
            } else {
                filter = Some(text);
            }
        }
        let Some(access) = self.scan_access(reads, table, key, ordered)? else {
            return Ok(None);
        };
        let project = slot == *inner
            && (strategy.hash_build_left().is_some()
                || matches!(strategy, JoinExecutionStrategy::Merge { .. }));
        let targets = self.scan_targets(table, slot, layout, project)?;
        let scan = RelationScan {
            relation: self.control.copy_text(&table.identity.name)?,
            schema: self.control.copy_text(&table.identity.schema)?,
            alias: self.control.copy_text(table.qualifier)?,
            sort_keys: ProductionVec::new(self.control).finish()?,
            presorted_key: None,
            access,
            condition,
            filter,
            targets,
            reduction: None,
            layout: None,
            index_columns: None,
            children: None,
            initialization: None,
        };
        Ok(Some(JoinAccess::Relation(
            self.control
                .finish(scan, self.control.empty_reservation())?
                .into_shared(&self.control)?,
        )))
    }

    fn plan(
        &self,
        reads: &dyn crate::query::table_read::QueryTableAccess,
    ) -> Result<Option<Produced<Vec<JoinInput>>>, SQLError> {
        let mut inputs = ProductionVec::new(self.control);
        inputs.reserve(self.sources.len())?;
        for (slot, source) in self.sources.iter().enumerate() {
            self.control.check()?;
            let Some(layout) = self.layout(slot, &inputs)? else {
                return Ok(None);
            };
            let Some(access) = (if source.table.is_some() {
                self.relation(reads, slot, &layout, &inputs)?
            } else {
                self.join(slot, &layout)?
            }) else {
                return Ok(None);
            };
            inputs.push_produced(self.control.finish(
                JoinInput { layout, access },
                self.control.empty_reservation(),
            )?)?;
        }
        Ok(Some(inputs.finish()?))
    }
}
