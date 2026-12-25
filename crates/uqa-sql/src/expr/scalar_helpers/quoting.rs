//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::memory::{Produced, ProductionControl};
pub use uqa_sql_types::expr::quoting::*;
pub(crate) fn quote_sql_identifier(
    ident: &str,
    control: &ProductionControl<'_>,
) -> crate::error::Result<Produced<String>> {
    let quotes = identifier_quotes(ident, control)?;
    if let Some(quotes) = quotes {
        crate::expr::text_size::check_allocation_size(ident.len() as u128 + quotes as u128 + 3)?;
    }
    Ok(render_identifier(ident, quotes, control)?)
}
