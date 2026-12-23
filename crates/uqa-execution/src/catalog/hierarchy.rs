//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Hierarchy names borrow immutable table identities and admit selected names and traversal nodes.

use uqa_core::{
    memory::{Produced, ProductionControl, ProductionMap, ProductionVec},
    RelationIdentity,
};
use uqa_sql::SQLError;

/// Partition trigger ancestry from one immutable relation generation, in nearest-owner order.
pub(crate) fn partition_trigger_sources<'a>(
    mut current: RelationIdentity,
    hierarchy: impl Fn(&RelationIdentity) -> Option<&'a uqa_sql::ast::TableHierarchy>,
) -> Result<Vec<RelationIdentity>, SQLError> {
    let mut sources = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    loop {
        if !visited.insert(current.clone()) {
            return Err(SQLError::Internal(format!(
                "trigger partition hierarchy contains a cycle at `{}`",
                current.qualified_name()
            )));
        }
        sources.push(current.clone());
        let hierarchy =
            hierarchy(&current).ok_or_else(|| SQLError::UnknownTable(current.qualified_name()))?;
        if hierarchy.partition_bound.is_none() {
            break;
        }
        let Some(parent) = hierarchy.parents.first() else {
            return Err(SQLError::Internal(format!(
                "partition `{}` has no parent",
                current.qualified_name()
            )));
        };
        current = RelationIdentity::from_legacy_name(parent).map_err(|error| {
            SQLError::Internal(format!(
                "decode query trigger partition parent `{parent}`: {error}"
            ))
        })?;
    }
    Ok(sources)
}

/// Traverse borrowed catalog identities in stable registry order. The adapter lends only table state; traversal, admission and cycle diagnostics belong to Execution.
pub fn hierarchy_scan_entries_with_control<'a, T: 'a, I, F, C>(
    root: &'a RelationIdentity,
    include_descendants: bool,
    entries: F,
    is_child: C,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError>
where
    F: Fn() -> I,
    I: Iterator<Item = (&'a RelationIdentity, &'a T)>,
    C: Fn(&T, &str) -> bool,
{
    let mut output = ProductionVec::new(*control);
    visit_hierarchy_entries(
        root,
        include_descendants,
        entries,
        is_child,
        control,
        |identity| {
            output.push_produced(identity.qualified_name_with_control(control)?)?;
            Ok(())
        },
    )?;
    Ok(output.finish()?)
}

/// Visit each identity while the caller retains the same catalog generation. Query scans project names and maintenance captures the object's durable identity.
pub fn visit_hierarchy_entries<'a, T: 'a, I, F, C, V>(
    root: &'a RelationIdentity,
    include_descendants: bool,
    entries: F,
    is_child: C,
    control: &ProductionControl<'_>,
    mut output: V,
) -> Result<(), SQLError>
where
    F: Fn() -> I,
    I: Iterator<Item = (&'a RelationIdentity, &'a T)>,
    C: Fn(&T, &str) -> bool,
    V: FnMut(&'a RelationIdentity) -> Result<(), SQLError>,
{
    if !include_descendants {
        return output(root);
    }
    HierarchyTraversal {
        entries,
        is_child,
        visiting: ProductionMap::new(*control),
        visited: ProductionMap::new(*control),
        output,
        control: *control,
    }
    .visit(root)
}

struct HierarchyTraversal<'a, 'c, F, C, V> {
    entries: F,
    is_child: C,
    visiting: ProductionMap<'c, &'a RelationIdentity, ()>,
    visited: ProductionMap<'c, &'a RelationIdentity, ()>,
    output: V,
    control: ProductionControl<'c>,
}
impl<'a, T: 'a, I, F, C, V> HierarchyTraversal<'a, '_, F, C, V>
where
    F: Fn() -> I,
    I: Iterator<Item = (&'a RelationIdentity, &'a T)>,
    C: Fn(&T, &str) -> bool,
    V: FnMut(&'a RelationIdentity) -> Result<(), SQLError>,
{
    fn visit(&mut self, parent: &'a RelationIdentity) -> Result<(), SQLError> {
        self.control.check()?;
        if self.visiting.get(parent).is_some() {
            let name = parent.qualified_name_with_control(&self.control)?;
            return Err(SQLError::Internal(
                self.control
                    .format(format_args!("table inheritance cycle reaches `{}`", &*name))?
                    .into_parts()
                    .0,
            ));
        }
        if self.visited.insert_copy(parent, ())?.is_some() {
            return Ok(());
        }
        self.visiting.insert_copy(parent, ())?;
        (self.output)(parent)?;
        let name = parent.qualified_name_with_control(&self.control)?;
        for (identity, table) in (self.entries)() {
            self.control.check()?;
            if (self.is_child)(table, &name) {
                self.visit(identity)?;
            }
        }
        self.visiting.remove(parent);
        Ok(())
    }
}

/// Order implicit relation locks by inheritance, including paths through unselected ancestors. A removal and a sample can otherwise each own the other's next table.
pub(crate) fn relation_lock_order(
    targets: &std::collections::BTreeSet<RelationIdentity>,
    parents: impl Fn(&RelationIdentity) -> Vec<String>,
) -> Result<Vec<RelationIdentity>, SQLError> {
    uqa_sql::catalog::dependencies::relation_dependency_order(
        targets,
        |relation| {
            parents(relation)
                .iter()
                .map(|name| RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal))
                .collect()
        },
        "cycle in relation inheritance while ordering locks",
    )
}
