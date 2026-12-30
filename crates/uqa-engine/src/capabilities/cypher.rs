//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind SQL Cypher execution to live graph state and the public graph transaction boundary.

use std::collections::BTreeMap;

use uqa_core::Value;
use uqa_execution::query::cypher::CypherTableRuntime;
use uqa_graph::cypher::{CypherError, ResultRow};
use uqa_storage::StorageBackendResult;

use crate::Engine;

impl CypherTableRuntime for Engine {
    fn current_transaction_is_read_only(&self) -> bool {
        self.current_transaction_is_read_only()
    }

    fn has_graph(&self, name: &str) -> StorageBackendResult<bool> {
        self.has_graph_in_execution(name)
    }

    fn label_kind(
        &self,
        graph: &str,
        label: &str,
    ) -> StorageBackendResult<Option<uqa_graph::LabelKind>> {
        Ok(self
            .graph_label_in_execution(graph, label)?
            .map(|(_, kind)| kind))
    }

    fn declare_label(
        &self,
        graph: &str,
        label: &str,
        kind: uqa_graph::LabelKind,
    ) -> StorageBackendResult<()> {
        self.create_graph_label(graph, label, kind).map(drop)
    }

    fn run_cypher(
        &self,
        graph: &str,
        query: &uqa_graph::cypher::CypherQuery,
        params: &BTreeMap<String, Value>,
        cursor: Option<&mut uqa_graph::cypher::WriteCursor>,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError> {
        self.execute_cypher(
            graph,
            crate::graphs::CypherRequest::Parsed {
                query,
                params,
                cursor,
            },
        )
    }
}
