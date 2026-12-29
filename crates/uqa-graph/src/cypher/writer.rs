//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Mutating Cypher executor: extends the read-only [`CypherExecutor`](crate::cypher::executor::CypherExecutor)
//! pipeline with `CREATE`, `SET`, `MERGE`, `DELETE` / `DETACH DELETE`,
//! and `UNWIND` clauses. Reads delegate to a transient
//! [`CypherExecutor`](crate::cypher::executor::CypherExecutor) view that borrows the store immutably.

use std::collections::BTreeMap;

use uqa_core::{Edge, EdgeId, Value, Vertex, VertexId};

use crate::cypher::ast::{
    CreateClause, CypherClause, CypherExpr, CypherQuery, DeleteClause, MergeClause, NodePattern,
    PathElement, PathPattern, PropertyAccess, RelDirection, RelPattern, SetClause, SetItem,
    SetOperator, Variable,
};
use crate::cypher::executor::{
    Binding, BindingRow, CypherError, PatternCache, ResultRow, StatementReader,
};
use crate::store::GraphStore;

/// Mutating Cypher executor. Holds a unique borrow of the graph store
/// and a copy of the parameter map; reads are routed through a
/// transient read-only view.
pub struct CypherWriter<'a, G: GraphStore> {
    pub store: &'a mut G,
    pub graph: String,
    pub params: BTreeMap<String, Value>,
}

impl<'a, G: GraphStore> CypherWriter<'a, G> {
    pub fn new(store: &'a mut G, graph: impl Into<String>) -> Self {
        Self {
            store,
            graph: graph.into(),
            params: BTreeMap::new(),
        }
    }

    pub fn with_params(mut self, params: BTreeMap<String, Value>) -> Self {
        self.params = params;
        self
    }

    pub fn execute(
        &mut self,
        query: &CypherQuery,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError> {
        self.execute_with_control(query, &uqa_core::memory::ProductionControl::uncontrolled())
    }

    pub fn execute_with_control(
        &mut self,
        query: &CypherQuery,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError> {
        WriteStatement {
            defaults: None,
            store: self.store,
            graph: &self.graph,
            params: &self.params,
            patterns: PatternCache::new(control),
        }
        .execute(query, None)
    }
}

type LabelLookup<'a> = dyn Fn(&str, &str) -> Result<Option<u32>, CypherError> + 'a;

struct IDDefaults<'a> {
    graphs: BTreeMap<u32, String>,
    lookup: &'a LabelLookup<'a>,
}

impl CypherWriter<'_, crate::GraphStoreHandle> {
    /// Execute with the database's label catalog. The ID column default binds the
    /// sequence to the relation and resolves the graph and label names at execution.
    pub fn execute_in_catalog(
        store: &mut crate::GraphStoreHandle,
        graph: &str,
        params: &BTreeMap<String, Value>,
        query: &CypherQuery,
        control: &uqa_core::memory::ProductionControl<'_>,
        cursor: Option<&mut WriteCursor>,
        lookup: impl Fn(&str, &str) -> Result<Option<u32>, CypherError>,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError> {
        let labels = super::labels::statement_labels(store, graph, query)?;
        let graphs = labels
            .into_iter()
            .filter_map(|label| {
                let origin = label.default_graph?;
                (origin != graph).then_some((label.id, origin))
            })
            .collect();
        WriteStatement {
            store,
            graph,
            params,
            patterns: PatternCache::new(control),
            defaults: Some(&IDDefaults {
                graphs,
                lookup: &lookup,
            }),
        }
        .execute(query, cursor)
    }
}

/// Bindings retained by a SQL scan between requests. Store access and
/// transaction publication remain inside each execution call.
#[derive(Default)]
pub struct WriteCursor {
    pipeline: Option<WritePipeline>,
    exhausted: bool,
}

struct WritePipeline {
    inputs: Vec<(usize, std::vec::IntoIter<BindingRow>)>,
    range: std::ops::Range<usize>,
    position: usize,
}

impl WriteCursor {
    pub fn exhausted(&self) -> bool {
        self.exhausted
    }
}

struct WriteStatement<'a, G: GraphStore> {
    defaults: Option<&'a IDDefaults<'a>>,
    store: &'a mut G,
    graph: &'a str,
    params: &'a BTreeMap<String, Value>,
    patterns: PatternCache,
}

impl<G: GraphStore> WriteStatement<'_, G> {
    fn reader(&self) -> StatementReader<'_, G> {
        StatementReader::new(&*self.store, self.graph, self.params, &self.patterns)
    }

    fn execute(
        &mut self,
        query: &CypherQuery,
        cursor: Option<&mut WriteCursor>,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError> {
        let mut owned = WriteCursor::default();
        let drain = cursor.is_none();
        let cursor = cursor.unwrap_or(&mut owned);
        if cursor.exhausted {
            return Ok((Vec::new(), Vec::new()));
        }
        let Some((CypherClause::Return(output), clauses)) = query.clauses.split_last() else {
            cursor.exhausted = true;
            self.apply(&query.clauses, vec![BindingRow::new()])?;
            return Ok((Vec::new(), Vec::new()));
        };
        if output.requires_all_bindings() {
            cursor.exhausted = true;
            let bindings = self.apply(clauses, vec![BindingRow::new()])?;
            return self.reader().exec_return_like(
                &output.items,
                output.distinct,
                output.order_by.as_deref(),
                output.skip.as_ref(),
                output.limit.as_ref(),
                &bindings,
            );
        }
        if cursor.pipeline.is_none() {
            let range = self
                .reader()
                .projection_bounds(output.skip.as_ref(), output.limit.as_ref())?;
            let mut inputs = Vec::new();
            if !range.is_empty() {
                // DELETE must see the complete edge set before checking any
                // incident vertex. Only its successors can stream one row at a time.
                let split = clauses
                    .iter()
                    .rposition(|c| matches!(c, CypherClause::With(_) | CypherClause::Delete(_)))
                    .map_or(0, |i| i + 1);
                let bindings = self.apply(&clauses[..split], vec![BindingRow::new()])?;
                inputs.push((split, bindings.into_iter()));
            }
            cursor.pipeline = Some(WritePipeline {
                inputs,
                range,
                position: 0,
            });
        }
        let pipeline = cursor.pipeline.as_mut().expect("initialized pipeline");
        let mut projected = Vec::new();
        while pipeline.position < pipeline.range.end {
            let Some((index, iter)) = pipeline.inputs.last_mut() else {
                break;
            };
            let Some(row) = iter.next() else {
                pipeline.inputs.pop();
                continue;
            };
            let index = *index;
            if let Some(clause) = clauses.get(index) {
                let rows = self.apply(std::slice::from_ref(clause), vec![row])?;
                pipeline.inputs.push((index + 1, rows.into_iter()));
                continue;
            }
            pipeline.position += 1;
            if pipeline.position > pipeline.range.start {
                projected.push(row);
                if !drain {
                    break;
                }
            }
        }
        cursor.exhausted = pipeline.position >= pipeline.range.end
            || pipeline.inputs.iter().all(|(_, i)| i.len() == 0);
        self.reader()
            .exec_return_like(&output.items, false, None, None, None, &projected)
    }

    fn apply(
        &mut self,
        clauses: &[CypherClause],
        mut bindings: Vec<BindingRow>,
    ) -> Result<Vec<BindingRow>, CypherError> {
        for clause in clauses {
            match clause {
                CypherClause::Match(m) => {
                    bindings = self.reader().exec_match(m, &bindings)?;
                }
                CypherClause::Create(c) => {
                    bindings = self.exec_create(c, bindings)?;
                }
                CypherClause::Merge(m) => {
                    bindings = self.exec_merge(m, bindings)?;
                }
                CypherClause::Set(s) => {
                    bindings = self.exec_set(s, bindings)?;
                }
                CypherClause::Delete(d) => {
                    bindings = self.exec_delete(d, bindings)?;
                }
                CypherClause::Unwind(u) => {
                    bindings = self.reader().exec_unwind(u, bindings)?;
                }
                CypherClause::With(w) => {
                    let (cols, projected) = self.reader().exec_return_like(
                        &w.items,
                        w.distinct,
                        w.order_by.as_deref(),
                        w.skip.as_ref(),
                        w.limit.as_ref(),
                        &bindings,
                    )?;
                    let reader = self.reader();
                    let mut next = Vec::with_capacity(projected.len());
                    for row in projected {
                        if let Some(filter) = &w.r#where {
                            if !reader.where_passes(filter, &row)? {
                                continue;
                            }
                        }
                        next.push(StatementReader::<G>::row_to_bindings(&cols, &row));
                    }
                    bindings = next;
                }
                CypherClause::Return(_) => {
                    return Err(CypherError::Unsupported("RETURN must end the query".into()))
                }
            }
        }
        Ok(bindings)
    }

    // -----------------------------------------------------------------
    // CREATE
    // -----------------------------------------------------------------

    fn exec_create(
        &mut self,
        clause: &CreateClause,
        bindings: Vec<BindingRow>,
    ) -> Result<Vec<BindingRow>, CypherError> {
        let mut next = Vec::with_capacity(bindings.len());
        for mut row in bindings {
            for pattern in &clause.patterns {
                self.create_path(pattern, &mut row)?;
            }
            next.push(row);
        }
        Ok(next)
    }

    fn create_path(
        &mut self,
        pattern: &PathPattern,
        row: &mut BindingRow,
    ) -> Result<(), CypherError> {
        let elements = &pattern.elements;
        // The vertex id the path currently stands on. Anonymous nodes
        // participate positionally without a variable binding.
        let mut position: Option<VertexId> = None;
        let mut idx = 0;
        while idx < elements.len() {
            match &elements[idx] {
                PathElement::Node(np) => {
                    position = Some(self.resolve_or_create_vertex(np, row)?);
                    idx += 1;
                }
                PathElement::Rel(rp) => {
                    let Some(PathElement::Node(next_np)) = elements.get(idx + 1) else {
                        return Err(CypherError::Unsupported("path must end on a node".into()));
                    };
                    let src_id = position.ok_or_else(|| {
                        CypherError::Unsupported("relationship without prior node".into())
                    })?;
                    let tgt_id = self.resolve_or_create_vertex(next_np, row)?;
                    let edge = self.create_edge(rp, row, src_id, tgt_id)?;
                    if let Some(var) = &rp.variable {
                        row.insert(var.clone(), Binding::Edge(edge));
                    }
                    position = Some(tgt_id);
                    idx += 2;
                }
            }
        }
        Ok(())
    }

    /// Vertex id for a CREATE node pattern: reuse the bound vertex when
    /// the variable already resolves to one, otherwise create a fresh
    /// vertex (binding it when a variable is present).
    fn resolve_or_create_vertex(
        &mut self,
        np: &NodePattern,
        row: &mut BindingRow,
    ) -> Result<VertexId, CypherError> {
        if let Some(var) = &np.variable {
            match row.get(var) {
                Some(Binding::Vertex(v)) => return Ok(v.vertex_id),
                Some(_) => {
                    return Err(CypherError::TypeError(format!("{var:?} is not a vertex")));
                }
                None => {}
            }
        }
        let vertex = self.create_vertex(np, row)?;
        let id = vertex.vertex_id;
        if let Some(var) = &np.variable {
            row.insert(var.clone(), Binding::Vertex(vertex));
        }
        Ok(id)
    }

    fn allocate(&mut self, label: &str, kind: crate::LabelKind) -> Result<u64, CypherError> {
        let defaults = self.defaults;
        self.store
            .allocate_label_entry(label, self.graph, kind, |id| {
                let Some(defaults) = defaults else {
                    return Ok(id);
                };
                let Some(graph) = defaults.graphs.get(&crate::graphid_label_id(id)) else {
                    return Ok(id);
                };
                let name = if label.is_empty() {
                    kind.default_label_name()
                } else {
                    label
                };
                let Some(prefix) = (defaults.lookup)(graph, name)? else {
                    return Err(CypherError::Diagnostic(super::CypherDiagnostic {
                        sqlstate: "22023",
                        message: format!("label_id must be 1 .. {}", crate::MAX_GRAPHID_LABEL_ID),
                        detail: None,
                        hint: None,
                    }));
                };
                Ok(crate::make_graphid(prefix, crate::graphid_sequence(id))?)
            })
    }
    fn create_vertex(
        &mut self,
        pat: &NodePattern,
        row: &BindingRow,
    ) -> Result<Vertex, CypherError> {
        let label = pat.labels.first().cloned().unwrap_or_default();
        let mut props: BTreeMap<String, Value> = BTreeMap::new();
        if let Some(map) = &pat.properties {
            let reader = self.reader();
            for (k, expr) in map {
                props.insert(k.clone(), reader.eval(expr, row)?);
            }
        }
        let vid = self.allocate(&label, crate::LabelKind::Vertex)?;
        let vertex = Vertex {
            vertex_id: vid,
            label,
            properties: props,
        };
        self.store.add_vertex(vertex.clone(), self.graph)?;
        Ok(vertex)
    }

    fn create_edge(
        &mut self,
        pat: &RelPattern,
        row: &BindingRow,
        mut src_id: VertexId,
        mut tgt_id: VertexId,
    ) -> Result<Edge, CypherError> {
        if pat.direction == RelDirection::Left {
            std::mem::swap(&mut src_id, &mut tgt_id);
        }
        let label = pat.types.first().cloned().unwrap_or_default();
        let mut props: BTreeMap<String, Value> = BTreeMap::new();
        if let Some(map) = &pat.properties {
            let reader = self.reader();
            for (k, expr) in map {
                props.insert(k.clone(), reader.eval(expr, row)?);
            }
        }
        let eid = self.allocate(&label, crate::LabelKind::Edge)?;
        let edge = Edge {
            edge_id: eid,
            source_id: src_id,
            target_id: tgt_id,
            label,
            properties: props,
        };
        self.store.add_edge(edge.clone(), self.graph)?;
        Ok(edge)
    }

    // -----------------------------------------------------------------
    // SET
    // -----------------------------------------------------------------

    fn exec_set(
        &mut self,
        clause: &SetClause,
        bindings: Vec<BindingRow>,
    ) -> Result<Vec<BindingRow>, CypherError> {
        let mut next = Vec::with_capacity(bindings.len());
        for mut row in bindings {
            for item in &clause.items {
                self.apply_set_item(item, &mut row)?;
            }
            next.push(row);
        }
        Ok(next)
    }

    fn apply_set_item(&mut self, item: &SetItem, row: &mut BindingRow) -> Result<(), CypherError> {
        let value = self.reader().eval(&item.value, row)?;
        match &item.target {
            CypherExpr::PropertyAccess(PropertyAccess { variable, keys }) => {
                let Some(binding) = row.get(variable).cloned() else {
                    return Err(CypherError::UndefinedVariable(variable.clone()));
                };
                match binding {
                    Binding::Vertex(vertex) => {
                        let mut new_props = vertex.properties.clone();
                        apply_property_update(&mut new_props, keys, &value, item.operator)?;
                        let updated = Vertex {
                            vertex_id: vertex.vertex_id,
                            label: vertex.label.clone(),
                            properties: new_props,
                        };
                        self.store.add_vertex(updated.clone(), self.graph)?;
                        row.insert(variable.clone(), Binding::Vertex(updated));
                    }
                    Binding::Edge(edge) => {
                        let mut new_props = edge.properties.clone();
                        apply_property_update(&mut new_props, keys, &value, item.operator)?;
                        let updated = Edge {
                            edge_id: edge.edge_id,
                            source_id: edge.source_id,
                            target_id: edge.target_id,
                            label: edge.label.clone(),
                            properties: new_props,
                        };
                        self.store.add_edge(updated.clone(), self.graph)?;
                        row.insert(variable.clone(), Binding::Edge(updated));
                    }
                    _ => {
                        return Err(CypherError::TypeError(format!(
                            "SET target {variable:?} is not a vertex or edge"
                        )));
                    }
                }
            }
            CypherExpr::Variable(Variable { name }) => {
                // `SET n = {props}` or `SET n += {props}`.
                let Value::Map(replacement) = value else {
                    return Err(CypherError::TypeError(
                        "SET <var> = <expr> requires a map RHS".into(),
                    ));
                };
                let Some(binding) = row.get(name).cloned() else {
                    return Err(CypherError::UndefinedVariable(name.clone()));
                };
                if let Binding::Vertex(vertex) = binding {
                    let mut new_props = match item.operator {
                        SetOperator::Assign => BTreeMap::new(),
                        SetOperator::Update => vertex.properties.clone(),
                    };
                    new_props.extend(replacement);
                    let updated = Vertex {
                        vertex_id: vertex.vertex_id,
                        label: vertex.label.clone(),
                        properties: new_props,
                    };
                    self.store.add_vertex(updated.clone(), self.graph)?;
                    row.insert(name.clone(), Binding::Vertex(updated));
                } else {
                    return Err(CypherError::TypeError(format!(
                        "SET {name:?} target must be a vertex"
                    )));
                }
            }
            other => {
                return Err(CypherError::Unsupported(format!("SET target {other:?}")));
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // DELETE / DETACH DELETE
    // -----------------------------------------------------------------

    fn exec_delete(
        &mut self,
        clause: &DeleteClause,
        bindings: Vec<BindingRow>,
    ) -> Result<Vec<BindingRow>, CypherError> {
        let mut to_delete_vertices: Vec<VertexId> = Vec::new();
        let mut to_delete_edges: Vec<EdgeId> = Vec::new();
        for row in &bindings {
            for expr in &clause.expressions {
                let CypherExpr::Variable(Variable { name }) = expr else {
                    return Err(CypherError::Unsupported(
                        "DELETE only supports bare variable references".into(),
                    ));
                };
                let Some(binding) = row.get(name) else {
                    return Err(CypherError::UndefinedVariable(name.clone()));
                };
                match binding {
                    Binding::Vertex(v) => to_delete_vertices.push(v.vertex_id),
                    Binding::Edge(e) => to_delete_edges.push(e.edge_id),
                    _ => {
                        return Err(CypherError::TypeError(format!(
                            "DELETE {name:?} is not a vertex or edge"
                        )));
                    }
                }
            }
        }
        // Edges first to avoid double-delete via vertex DETACH paths.
        to_delete_edges.sort_unstable();
        to_delete_edges.dedup();
        for eid in &to_delete_edges {
            self.store.remove_edge(*eid, self.graph)?;
        }
        to_delete_vertices.sort_unstable();
        to_delete_vertices.dedup();
        for vid in &to_delete_vertices {
            if !clause.detach {
                let has_out = !self.store.out_edge_ids(*vid, self.graph)?.is_empty();
                let has_in = !self.store.in_edge_ids(*vid, self.graph)?.is_empty();
                if has_out || has_in {
                    return Err(CypherError::TypeError(format!(
                        "cannot delete vertex {vid}: has incident edges, use DETACH DELETE"
                    )));
                }
            }
            self.store.remove_vertex(*vid, self.graph)?;
        }
        Ok(bindings)
    }

    // -----------------------------------------------------------------
    // MERGE
    // -----------------------------------------------------------------

    fn exec_merge(
        &mut self,
        clause: &MergeClause,
        bindings: Vec<BindingRow>,
    ) -> Result<Vec<BindingRow>, CypherError> {
        let mut next: Vec<BindingRow> = Vec::new();
        for row in bindings {
            let matches = self.reader().match_path_pattern(&clause.pattern, &row)?;
            if matches.is_empty() {
                let mut row = row;
                self.create_path(&clause.pattern, &mut row)?;
                if let Some(items) = &clause.on_create_set {
                    for item in items {
                        self.apply_set_item(item, &mut row)?;
                    }
                }
                next.push(row);
            } else {
                for mut matched in matches {
                    if let Some(items) = &clause.on_match_set {
                        for item in items {
                            self.apply_set_item(item, &mut matched)?;
                        }
                    }
                    next.push(matched);
                }
            }
        }
        Ok(next)
    }

    // -----------------------------------------------------------------
    // UNWIND
    // -----------------------------------------------------------------
}

fn apply_property_update(
    props: &mut BTreeMap<String, Value>,
    keys: &[String],
    value: &Value,
    op: SetOperator,
) -> Result<(), CypherError> {
    if keys.is_empty() {
        return Err(CypherError::TypeError(
            "SET property path must contain at least one key".to_string(),
        ));
    }
    if keys.len() == 1 {
        let key = keys[0].clone();
        match (op, value) {
            (SetOperator::Update, Value::Map(rhs)) => {
                let mut existing = match props.remove(&key) {
                    Some(Value::Map(m)) => m,
                    _ => BTreeMap::new(),
                };
                existing.extend(rhs.clone());
                props.insert(key, Value::Map(existing));
            }
            _ => {
                props.insert(key, value.clone());
            }
        }
        return Ok(());
    }
    // Nested path: descend, creating maps as needed.
    let mut cursor = props;
    for key in &keys[..keys.len() - 1] {
        let entry = cursor
            .entry(key.clone())
            .or_insert_with(|| Value::Map(BTreeMap::new()));
        if !matches!(entry, Value::Map(_)) {
            *entry = Value::Map(BTreeMap::new());
        }
        let Value::Map(inner) = entry else {
            return Err(CypherError::TypeError(format!(
                "SET property path component {key:?} is not a map"
            )));
        };
        cursor = inner;
    }
    let Some(leaf) = keys.last().cloned() else {
        return Err(CypherError::TypeError(
            "SET property path must contain at least one key".to_string(),
        ));
    };
    cursor.insert(leaf, value.clone());
    Ok(())
}
