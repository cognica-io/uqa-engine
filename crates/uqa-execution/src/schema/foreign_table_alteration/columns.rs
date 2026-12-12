//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Delete foreign columns through the same dependency lifecycle as dependent type and routine removal.

use super::ForeignTableAlterContext;
use crate::schema::deletion::{perform_deletion, required_address};
use uqa_core::RelationIdentity;
use uqa_sql::{ast::DropColumnAction, SQLError};

pub(super) fn drop_columns(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    actions: &[DropColumnAction],
) -> Result<(), SQLError> {
    let deletion = context.deletion.catalog_removal_context();
    let name = relation.qualified_name();
    deletion
        .events
        .ensure_no_pending_trigger_events(&name, "ALTER TABLE")?;
    for action in actions {
        let table = context
            .catalog
            .table(relation)
            .ok_or_else(|| SQLError::Internal("altered foreign table disappeared".into()))?;
        if !uqa_sql::schema::columns::validate_drop_column(
            &table.columns,
            &name,
            &action.name,
            action.if_exists,
        )? {
            context
                .notices
                .push(uqa_sql::schema::columns::missing_drop_column_notice(
                    &relation.name,
                    &action.name,
                ));
            continue;
        }
        perform_deletion(
            &deletion,
            |dependencies| {
                Ok(vec![required_address(
                    dependencies.relation_address(relation, Some(&action.name)),
                    || format!("column {} of foreign table {name}", action.name),
                )?])
            },
            action.cascade,
        )?;
    }
    Ok(())
}

pub(super) fn drop_constraints(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    actions: &[uqa_sql::ast::DropConstraintAction],
) -> Result<(), SQLError> {
    let deletion = context.deletion.catalog_removal_context();
    deletion
        .events
        .ensure_no_pending_trigger_events(&relation.qualified_name(), "ALTER TABLE")?;
    for action in actions {
        perform_deletion(
            &deletion,
            |dependencies| {
                if let Some(address) = dependencies.relation_member_address(
                    uqa_sql::catalog::dependencies::CONSTRAINT_CLASS,
                    relation,
                    &action.name,
                ) {
                    return Ok(vec![address]);
                }
                let message = format!(
                    "constraint \"{}\" of relation \"{}\" does not exist",
                    action.name, relation.name
                );
                if action.if_exists {
                    context
                        .notices
                        .push(uqa_sql::SQLNotice::notice(format!("{message}, skipping")));
                    Ok(Vec::new())
                } else {
                    Err(SQLError::Routine {
                        sqlstate: "42704".into(),
                        message,
                    })
                }
            },
            action.cascade,
        )?;
    }
    Ok(())
}

pub(crate) fn rename(
    context: &ForeignTableAlterContext<'_>,
    relation: &RelationIdentity,
    from: &str,
    to: &str,
) -> Result<(), SQLError> {
    context.locks.prepare_definition_write()?;
    let mut table = context
        .catalog
        .table(relation)
        .ok_or_else(|| SQLError::UnknownTable(relation.qualified_name()))?;
    let mut security =
        super::foreign_table_security(context.catalog, relation, &relation.qualified_name())?;
    uqa_sql::schema::columns::renamed_column_position(
        &relation.name,
        table.columns.iter().map(|col| col.name.as_str()),
        from,
        to,
        true,
    )?;
    uqa_sql::schema::foreign_tables::dependencies::rename_foreign_column(
        &mut table.columns,
        &mut table.checks,
        from,
        to,
    )?;
    context.dependencies.column_rename_context().rename(
        relation,
        table.relation_oids(),
        from,
        to,
        |_, location| {
            security.rename_attribute(from, to, location);
            let mut next = context.publication.foreign_catalog();
            next.insert(relation.clone(), table.clone(), security.clone())?;
            context
                .publication
                .persist_definition(relation, &table, &security)
                .map_err(|error| {
                    uqa_sql::catalog::errors::storage_error("rename foreign column", &error)
                })?;
            context.publication.publish_foreign_catalog(next);
            if let Some(rows) = context.publication.memory_tables_write().get_mut(relation) {
                for row in rows {
                    if let Some(value) = row.remove(from) {
                        row.insert(to.to_owned(), value);
                    }
                }
            }
            Ok(())
        },
    )
}
