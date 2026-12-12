//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish a view column rename through the existing dependency owners.

use super::{StoredView, ViewAlterContext};
use uqa_core::RelationIdentity;
use uqa_sql::{catalog::resolution::RelationKind, SQLError};

pub(super) fn rename(
    context: &ViewAlterContext<'_>,
    relation: &RelationIdentity,
    mut view: StoredView,
    from: &str,
    to: &str,
) -> Result<(), SQLError> {
    let kind = RelationKind::from(view.kind);
    let oids = view.relation_oids();
    let columns = view
        .output_columns
        .as_mut()
        .ok_or_else(|| SQLError::Internal("view has no retained output names".into()))?;
    let position = uqa_sql::schema::columns::renamed_column_position(
        &relation.name,
        columns.iter().map(String::as_str),
        from,
        to,
        kind.has_system_columns(),
    )?;
    to.clone_into(&mut columns[position]);
    context.dependencies.column_rename_context().rename(
        relation,
        oids,
        from,
        to,
        |canonical, location| {
            view.security.rename_attribute(from, to, location);
            for row in &mut view.materialized_rows {
                if let Some(value) = row.remove(from) {
                    row.insert(to.to_owned(), value);
                }
            }
            super::publish_altered_view(context, relation, canonical, kind.description(), view)
        },
    )
}
