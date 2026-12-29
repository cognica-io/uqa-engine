//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Procedure declarations for the Apache AGE graph and label commands.

use super::{
    pg_type_oid, AGEBaseType, AGEFunction, BuiltinRoutineCatalogEntry, ColumnType, LazyLock,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AGELifecycleCommand {
    CreateGraph,
    DropGraph,
    GraphExists,
    CreateVertexLabel,
    CreateEdgeLabel,
    DropLabel,
    AlterGraph,
}

impl AGELifecycleCommand {
    pub const fn name(self) -> &'static str {
        match self {
            Self::CreateGraph => "create_graph",
            Self::DropGraph => "drop_graph",
            Self::GraphExists => "graph_exists",
            Self::CreateVertexLabel => "create_vlabel",
            Self::CreateEdgeLabel => "create_elabel",
            Self::DropLabel => "drop_label",
            Self::AlterGraph => "alter_graph",
        }
    }

    pub(super) fn result_type(self) -> ColumnType {
        match self {
            Self::GraphExists => AGEBaseType::Value.column_type(),
            _ => ColumnType::Void,
        }
    }

    /// The trailing defaults exposed by the management signatures.
    pub fn default_arguments(self) -> &'static [crate::ScalarExpr] {
        static DEFAULT: [crate::ScalarExpr; 1] =
            [crate::ScalarExpr::Literal(uqa_core::Value::Bool(false))];
        match self {
            Self::DropGraph | Self::DropLabel => &DEFAULT,
            _ => &[],
        }
    }

    pub(super) fn entry(self) -> BuiltinRoutineCatalogEntry {
        use crate::ast::ExpressionPseudoType::CString;
        static GRAPH: LazyLock<[i64; 1]> = LazyLock::new(|| [pg_type_oid(&ColumnType::Name)]);
        static DROP_GRAPH: LazyLock<[i64; 2]> =
            LazyLock::new(|| [GRAPH[0], pg_type_oid(&ColumnType::Boolean)]);
        static DROP_LABEL: LazyLock<[i64; 3]> =
            LazyLock::new(|| [GRAPH[0], GRAPH[0], DROP_GRAPH[1]]);
        static ALTER_GRAPH: LazyLock<[i64; 3]> =
            LazyLock::new(|| [GRAPH[0], CString as i64, GRAPH[0]]);
        let function = AGEFunction::Lifecycle(self);
        let (types, names): (&[i64], &[&str]) = match self {
            Self::CreateGraph | Self::GraphExists => (&*GRAPH, &["graph_name"]),
            Self::DropGraph => (&*DROP_GRAPH, &["graph_name", "cascade"]),
            Self::CreateVertexLabel | Self::CreateEdgeLabel => {
                (&[CString as i64; 2], &["graph_name", "label_name"])
            }
            Self::DropLabel => (&*DROP_LABEL, &["graph_name", "label_name", "force"]),
            Self::AlterGraph => (&*ALTER_GRAPH, &["graph_name", "operation", "new_value"]),
        };
        BuiltinRoutineCatalogEntry {
            oid: function.oid(),
            name: self.name(),
            kind: "f",
            strict: false,
            volatility: "v",
            parallel: "u",
            leakproof: false,
            return_type: pg_type_oid(&self.result_type()),
            argument_types: types,
            argument_names: names,
            default_arguments: self.default_arguments().len(),
            argument_defaults: (!self.default_arguments().is_empty())
                .then_some(super::super::FALSE_NODE),
            source: function.source(),
        }
    }
}
