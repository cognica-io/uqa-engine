//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical generated-column evaluation supplied by execution.

pub(crate) use uqa_execution::query::generated::*;

impl TextSearchSource for crate::state::DurableCatalogState {
    fn search_definitions(
        &self,
    ) -> uqa_core::memory::RetainedValue<
        uqa_sql::catalog::text_search::definitions::TextSearchDefinitions,
    > {
        self.text_search_definitions.snapshot()
    }
}

impl GeneratedColumnCatalog for crate::Engine {
    fn generated_catalog(&self) -> GeneratedCatalog {
        GeneratedCatalog {
            source: self.durable.clone(),
            notices: self.runtime.notices.clone(),
        }
    }
}
