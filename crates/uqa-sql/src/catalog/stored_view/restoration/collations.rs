//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Order catalog metadata upgrades through the stored queries' actual relation dependencies.

use super::{BTreeSet, RelationIdentity, StoredView};
use crate::SQLError;

/// Visit only the target definitions and their view dependencies, collecting each query once; intermediate ordinary views can connect two materialized views requiring migration.
pub fn view_metadata_dependency_order(
    views: &impl crate::catalog::named_definitions::NamedDefinitionView<StoredView, RelationIdentity>,
    targets: &BTreeSet<RelationIdentity>,
) -> Result<Vec<RelationIdentity>, SQLError> {
    crate::catalog::dependencies::relation_dependency_order(
        targets,
        |relation| {
            let view = views.get(relation).ok_or_else(|| {
                SQLError::Internal("view disappeared during metadata dependency analysis".into())
            })?;
            let mut dependencies = crate::catalog::events::RuleDependencies::default();
            crate::catalog::events::dependencies::collect_query_relation_dependencies(
                &view.query,
                &mut dependencies,
                &BTreeSet::new(),
            )?;
            Ok(dependencies
                .relations
                .into_iter()
                .filter(|identity| views.contains_key(identity))
                .collect())
        },
        "stored view metadata has a recursive dependency",
    )
}
