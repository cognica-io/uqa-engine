//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable dependency order for a subset of catalog relations.

use crate::SQLError;
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::RelationIdentity;

/// Follow intermediate dependencies without adding them to the result. Choosing the least eligible identity keeps the relative order of shared targets independent of the requested subset.
pub fn relation_dependency_order(
    targets: &BTreeSet<RelationIdentity>,
    mut dependencies: impl FnMut(&RelationIdentity) -> Result<BTreeSet<RelationIdentity>, SQLError>,
    cycle: &str,
) -> Result<Vec<RelationIdentity>, SQLError> {
    let mut remaining = BTreeMap::new();
    let mut dependents: BTreeMap<RelationIdentity, Vec<RelationIdentity>> = BTreeMap::new();
    let mut pending = targets.iter().cloned().collect::<Vec<_>>();
    while let Some(relation) = pending.pop() {
        if remaining.contains_key(&relation) {
            continue;
        }
        let inputs = dependencies(&relation)?;
        remaining.insert(relation.clone(), inputs.len());
        for dependency in inputs {
            dependents
                .entry(dependency.clone())
                .or_default()
                .push(relation.clone());
            pending.push(dependency);
        }
    }
    let mut ready = remaining
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(relation, _)| relation.clone())
        .collect::<BTreeSet<_>>();
    let mut ordered = Vec::with_capacity(targets.len());
    let mut visited = 0;
    while let Some(relation) = ready.pop_first() {
        visited += 1;
        if targets.contains(&relation) {
            ordered.push(relation.clone());
        }
        for dependent in dependents.remove(&relation).unwrap_or_default() {
            let count = remaining
                .get_mut(&dependent)
                .expect("registered relation dependency");
            *count -= 1;
            if *count == 0 {
                ready.insert(dependent);
            }
        }
    }
    if visited != remaining.len() {
        return Err(SQLError::Internal(cycle.into()));
    }
    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intermediates_establish_order_without_joining_the_requested_set() {
        let id = |name: &str| RelationIdentity::new("public", name);
        let parent = id("z_parent");
        let middle = id("middle");
        let child = id("a_child");
        let targets = BTreeSet::from([parent.clone(), child.clone()]);
        let ordered = relation_dependency_order(
            &targets,
            |relation| {
                Ok(if relation == &child {
                    BTreeSet::from([middle.clone()])
                } else if relation == &middle {
                    BTreeSet::from([parent.clone()])
                } else {
                    BTreeSet::new()
                })
            },
            "cycle",
        )
        .unwrap();
        assert_eq!(ordered, [parent, child]);
        assert!(relation_dependency_order(
            &targets,
            |relation| Ok(BTreeSet::from([relation.clone()])),
            "cycle"
        )
        .is_err());
    }
}
