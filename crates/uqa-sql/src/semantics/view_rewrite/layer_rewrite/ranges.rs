//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve repeated local relation names before assigning physical column slots.

mod nested;

use super::{qualifiers, scalars};
use crate::{
    ast::CompositeTypeReference,
    ir::ScalarExpr,
    plan::{
        MutableQueryPlan, MutableSourcePlan, OwnedScalarExpr, RelationalPlan, SourceChildSlot,
        SourcePlan,
    },
    SQLError,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionMap, ProductionVec};

/// A join alias creates a separate namespace. Scan each unaliased table
/// once and charge the borrowed name map to the binding workspace.
pub(crate) fn repeated(
    source: &SourcePlan,
    outer: Option<&crate::RowSchema>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let SourcePlan::Join { left, right, .. } = source else {
        return Ok(
            matches!(source, SourcePlan::Table { qualifier, alias:None,.. }
            if outer.is_some_and(|schema|schema.has_qualifier(qualifier))),
        );
    };
    let mut names = ProductionMap::new(*control);
    Ok(visit_names(left, outer, &mut names, control)?
        || visit_names(right, outer, &mut names, control)?)
}

fn visit_names<'a>(
    source: &'a SourcePlan,
    outer: Option<&crate::RowSchema>,
    names: &mut ProductionMap<'_, &'a str, ()>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    match source {
        SourcePlan::Table {
            qualifier,
            alias: None,
            ..
        } => Ok(outer.is_some_and(|schema| schema.has_qualifier(qualifier))
            || names.insert_copy(qualifier.as_str(), ())?.is_some()),
        SourcePlan::Join {
            left,
            right,
            alias: None,
            ..
        } => {
            Ok(visit_names(left, outer, names, control)?
                || visit_names(right, outer, names, control)?)
        }
        SourcePlan::Join { .. } => repeated(source, outer, control),
        _ => Ok(false),
    }
}

struct Range {
    ordinal: usize,
    assigned: bool,
    relation: CompositeTypeReference,
    physical: String,
}

type Resolve<'a> =
    dyn FnMut(&SourcePlan) -> Result<Option<Produced<CompositeTypeReference>>, SQLError> + 'a;

/// Bind names only once. The assigned physical qualifiers follow the same
/// source and expression ownership path as updatable view renaming.
pub(crate) fn select(
    query: MutableQueryPlan,
    outer: Option<&crate::RowSchema>,
    resolve: &mut Resolve<'_>,
    control: &ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let mut names = qualifiers::available(&query, control)?;
    // An outer slot remains visible to ON even when only its peer is
    // referenced in this subquery. Reserve the complete input namespace.
    if let Some(outer) = outer {
        for name in outer.relation_qualifiers() {
            names.insert(name)?;
        }
    }
    let mut scopes = Scopes {
        resolve,
        names: &mut names,
        outer,
    };
    let mut visited = crate::semantics::SubquerySlots::new(scalars::query_count(&query), *control)?;
    let query = query.map_source_with_arena(control, |source, arena| {
        scopes.joins(
            source,
            control,
            &mut nested::SourceQueries {
                arena,
                visited: &mut visited,
            },
        )
    })?;
    let RelationalPlan::QueryBlock(block) = &query.root else {
        unreachable!()
    };
    let source = block.from.as_ref().expect("rewritten FROM");
    let mut ranges = ProductionVec::new(*control);
    let mut cursor = 0;
    scopes.collect(source, &mut ranges, &mut cursor, control)?;
    let Some(ranges) = assign_slots(ranges.finish()?, control)? else {
        return Ok(query);
    };
    let query = query.map_source(control, |source| rename(source, &ranges, &mut 0, control))?;
    let query = query.map_source_with_arena(control, |source, arena| {
        source_expressions(
            source,
            &ranges,
            &mut 0,
            false,
            resolve,
            control,
            &mut nested::SourceQueries {
                arena,
                visited: &mut visited,
            },
        )
    })?;
    nested::Binding {
        entries: &ranges,
        resolve,
        control: *control,
    }
    .expressions(query, &[], &visited)
}

// Keep duplicate identities for the ordinary peer-name check at the join
// where both entries first become visible.
fn assign_slots(
    input: Produced<Vec<Range>>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Vec<Range>>>, SQLError> {
    let (mut ranges, memory) = input.into_parts();
    for index in 0..ranges.len() {
        control.check()?;
        let (prior, current) = ranges.split_at_mut(index);
        let entry = &mut current[0];
        for previous in prior {
            if previous.relation.relation_oid == entry.relation.relation_oid {
                return Ok(None);
            }
            if previous.relation.name == entry.relation.name {
                previous.assigned = true;
                entry.assigned = true;
            }
        }
    }
    if ranges.iter().any(|entry| entry.assigned) {
        Ok(Some(control.finish(ranges, memory)?))
    } else {
        Ok(None)
    }
}

struct Scopes<'a, 'b, 'c> {
    resolve: &'a mut Resolve<'b>,
    names: &'a mut qualifiers::Names<'c>,
    outer: Option<&'a crate::RowSchema>,
}

impl Scopes<'_, '_, '_> {
    /// A join alias hides its children from the surrounding query but its
    /// own condition still has both input namespaces.
    fn joins(
        &mut self,
        mut source: MutableSourcePlan,
        control: &ProductionControl<'_>,
        queries: &mut nested::SourceQueries<'_, '_>,
    ) -> Result<MutableSourcePlan, SQLError> {
        control.check()?;
        if !matches!(&*source, SourcePlan::Join { .. }) {
            return Ok(source);
        }
        for slot in [SourceChildSlot::Left, SourceChildSlot::Right] {
            source =
                source.map_child(slot, control, |child| self.joins(child, control, queries))?;
        }
        let SourcePlan::Join {
            left,
            right,
            alias: Some(_),
            ..
        } = &*source
        else {
            return Ok(source);
        };
        if !repeated(&source, self.outer, control)? {
            return Ok(source);
        }
        let mut ranges = ProductionVec::new(*control);
        let mut cursor = 0;
        for child in [left, right] {
            self.collect(child, &mut ranges, &mut cursor, control)?;
        }
        let Some(ranges) = assign_slots(ranges.finish()?, control)? else {
            return Ok(source);
        };
        let mut cursor = 0;
        for slot in [SourceChildSlot::Left, SourceChildSlot::Right] {
            source = source.map_child(slot, control, |child| {
                rename(child, &ranges, &mut cursor, control)
            })?;
        }
        source_expressions(
            source,
            &ranges,
            &mut 0,
            true,
            self.resolve,
            control,
            queries,
        )
    }

    fn collect(
        &mut self,
        source: &SourcePlan,
        ranges: &mut ProductionVec<'_, Range>,
        cursor: &mut usize,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        control.check()?;
        match source {
            SourcePlan::Join {
                left,
                right,
                alias: None,
                ..
            } => {
                self.collect(left, ranges, cursor, control)?;
                self.collect(right, ranges, cursor, control)
            }
            SourcePlan::Table { alias: None, .. } => {
                let ordinal = *cursor;
                *cursor += 1;
                let Some(relation) = (self.resolve)(source)? else {
                    return Ok(());
                };
                let (relation, lease) = relation.into_parts();
                let (physical, slot_lease) = self.names.next(control)?.into_parts();
                let shadows_outer = self.outer.is_some_and(|schema| {
                    schema.has_qualifier(&relation.name)
                        && !schema.names_relation_in_schema(&relation.schema, &relation.name)
                });
                let entry = Range {
                    ordinal,
                    relation,
                    physical,
                    assigned: shadows_outer,
                };
                ranges.push_produced(control.finish(entry, control.combine(lease, slot_lease))?)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn needs_slot(entries: &[Range], name: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry.assigned && entry.relation.name == name)
}

fn repeated_name(entries: &[Range], name: &str) -> bool {
    let mut candidates = entries.iter().filter(|entry| entry.relation.name == name);
    let Some(first) = candidates.next() else {
        return false;
    };
    candidates.any(|entry| entry.relation.relation_oid != first.relation.relation_oid)
}

fn rename(
    mut input: MutableSourcePlan,
    entries: &[Range],
    cursor: &mut usize,
    control: &ProductionControl<'_>,
) -> Result<MutableSourcePlan, SQLError> {
    control.check()?;
    match &*input {
        SourcePlan::Join { alias: None, .. } => {
            for slot in [SourceChildSlot::Left, SourceChildSlot::Right] {
                input = input.map_child(slot, control, |source| {
                    rename(source, entries, cursor, control)
                })?;
            }
        }
        SourcePlan::Table { alias: None, .. } => {
            let index = *cursor;
            *cursor += 1;
            if let Some(selected) = entries.iter().find(|entry| entry.ordinal == index) {
                if selected.assigned {
                    return input.replace_table_reference(
                        None,
                        Some(control.copy_text(&selected.physical)?),
                        control,
                    );
                }
            }
        }
        _ => {}
    }
    Ok(input)
}

/// Source ranges occupy contiguous spans in FROM order. A lateral input
/// can only reference preceding ranges. A join has its own ON namespace.
fn source_expressions(
    mut source: MutableSourcePlan,
    entries: &[Range],
    cursor: &mut usize,
    alias_root: bool,
    resolve: &mut Resolve<'_>,
    control: &ProductionControl<'_>,
    queries: &mut nested::SourceQueries<'_, '_>,
) -> Result<MutableSourcePlan, SQLError> {
    control.check()?;
    let start = *cursor;
    let visible = match &*source {
        SourcePlan::Join { alias: Some(_), .. } if !alias_root => return Ok(source),
        SourcePlan::Join { .. } => {
            for child in [SourceChildSlot::Left, SourceChildSlot::Right] {
                source = source.map_child(child, control, |child| {
                    source_expressions(child, entries, cursor, false, resolve, control, queries)
                })?;
            }
            let first = entries.partition_point(|entry| entry.ordinal < start);
            let end = entries.partition_point(|entry| entry.ordinal < *cursor);
            &entries[first..end]
        }
        SourcePlan::Table { alias: None, .. } => {
            *cursor += 1;
            return Ok(source);
        }
        SourcePlan::Subquery { lateral: true, .. } => {
            let end = entries.partition_point(|entry| entry.ordinal < start);
            return source.map_query(control, |query| {
                nested::Binding {
                    entries: &entries[..end],
                    resolve,
                    control: *control,
                }
                .query(query, &[])
            });
        }
        _ => &entries[..entries.partition_point(|entry| entry.ordinal < start)],
    };
    scalars::source_node(source, control, &mut |expression| {
        queries.bind(
            &mut nested::Binding {
                entries: visible,
                resolve,
                control: *control,
            },
            expression,
            &[],
        )
    })
}

fn scalar(
    input: OwnedScalarExpr,
    entries: &[Range],
    shadowed: &[nested::Shadow],
    control: &ProductionControl<'_>,
) -> Result<OwnedScalarExpr, SQLError> {
    input.transform_nodes(control, &mut |_, input| {
        let (qualifier, owner) = match &*input {
            ScalarExpr::QualifiedColumn { qualifier, column } => {
                (qualifier.as_str(), column.namespace()?)
            }
            ScalarExpr::QualifiedStar(name) => (name.as_str(), name.namespace()?),
            _ => return Ok(input),
        };
        if !needs_slot(entries, qualifier) {
            return Ok(input);
        }
        if let Some(owner) = owner {
            if let Some(selected) = entries
                .iter()
                .find(|entry| entry.relation.schema == owner && entry.relation.name == qualifier)
            {
                if !shadowed
                    .iter()
                    .any(|mask| mask.ordinal == selected.ordinal && mask.qualified)
                {
                    return Ok(input.select_range(&selected.physical, control)?);
                }
            }
        } else if !shadowed.iter().any(|mask| {
            entries
                .iter()
                .any(|entry| entry.ordinal == mask.ordinal && entry.relation.name == qualifier)
        }) {
            if repeated_name(entries, qualifier) {
                return Err(SQLError::ambiguous_range(qualifier));
            }
            if let Some(selected) = entries
                .iter()
                .find(|entry| entry.relation.name == qualifier)
            {
                return Ok(input.select_range(&selected.physical, control)?);
            }
        }
        Ok(input)
    })
}

/// Preserve the SQL label when the local row needs its own physical slot
/// to avoid an outer relation with the same name.
pub(crate) fn whole_rows(
    mut query: MutableQueryPlan,
    source: &crate::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        return Ok(query);
    };
    for index in 0..block.projections.len() {
        let RelationalPlan::QueryBlock(block) = &query.root else {
            unreachable!()
        };
        let projection = &block.projections[index];
        if let ScalarExpr::Column(name) = &projection.expr {
            if projection.alias.is_none() && source.selected_row_range(name).is_some() {
                let alias = control.copy_text(name)?;
                query = query.replace_projection_alias(index, Some(alias), control)?;
            }
        }
    }
    scalars::query(query, scalars::Order::Rename, control, &mut |expression| {
        expression.transform_nodes(control, &mut |_, input| {
            if let ScalarExpr::Column(name) = &*input {
                if let Some(qualifier) = source.selected_row_range(name) {
                    return Ok(OwnedScalarExpr::positioned_column(
                        control.copy_text(qualifier)?,
                        None,
                        name.position(),
                        control,
                    )?);
                }
            }
            Ok(input)
        })
    })
}
