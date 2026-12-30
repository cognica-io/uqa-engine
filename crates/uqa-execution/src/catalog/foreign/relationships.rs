//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate the selected foreign wrappers, SQL callbacks, and foreign tables in normal admission order.

use crate::catalog::CatalogReadSnapshot;
use uqa_core::memory::ProductionControl;
use uqa_sql::SQLError;

pub(crate) fn has_bindings(snapshot: &CatalogReadSnapshot) -> bool {
    let definitions = &snapshot.definitions;
    !definitions.foreign_tables.is_empty()
        || !definitions.foreign_servers.is_empty()
        || !definitions.user_mappings.is_empty()
        || (!definitions.foreign_wrappers.is_empty() && !definitions.sql_user_functions.is_empty())
}

pub(crate) async fn validate(
    snapshot: &CatalogReadSnapshot,
    control: &ProductionControl<'_>,
    work: &mut (impl uqa_sql::catalog::CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &snapshot.definitions;
    super::reference::wrappers_with_work(
        &definitions.foreign_servers,
        &definitions.foreign_wrappers,
        control,
        work,
    )
    .await?;
    uqa_sql::catalog::foreign_wrapper::validate_functions_from_input(
        &definitions.foreign_wrappers,
        &definitions.sql_user_functions,
        control,
        work,
    )
    .await?;
    super::reference::servers_with_work(
        definitions.foreign_tables.values(),
        &definitions.foreign_servers,
        control,
        work,
    )
    .await?;
    definitions
        .user_mappings
        .validate_references_with_work(
            &definitions.foreign_servers,
            &definitions.roles,
            control,
            work,
        )
        .await
}
