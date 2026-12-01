//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Named graph entities, membership, and snapshot replacement.

use super::native::{graph, text};
use super::{params, Catalog, EdgeRow, GraphSnapshot, OptionalExtension, Result, SQLiteError};
use crate::graph::ids::{order_memberships, order_snapshot, unsigned_order};
use rusqlite::types::ValueRef;
use uqa_storage::GraphEntityKind;

impl Catalog {
    /// Indexed, graph-scoped hydration. LEFT JOIN retains invalid memberships
    /// so missing entities cannot silently disappear from a restored graph.
    pub fn load_named_graph_snapshot(&self, name: &str) -> Result<Option<GraphSnapshot>> {
        if let Some((mut result, namespace)) = self.read_native(|snapshot| {
            Ok((
                graph::load_snapshot(snapshot, name)?,
                snapshot.graph_identifier_namespace(None)?,
            ))
        })? {
            if let Some(snapshot) = result.as_mut() {
                order_snapshot(snapshot);
                snapshot.label_registry_json =
                    uqa_storage::catalog::graph_identifiers::export_registry(
                        &snapshot.label_registry_json,
                        name,
                        namespace,
                        |key| {
                            self.conn
                                .native_identifier_watermark(key)
                                .map_err(Into::into)
                        },
                    )?;
            }
            return Ok(result);
        }
        self.conn.with(|conn| {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM _named_graphs WHERE name = ?1)",
                [name], |row| row.get(0),
            )?;
            let mut stmt = conn.prepare_cached(
                "SELECT m.entity_type, m.entity_id, v.vertex_id, v.label, v.properties_json, \
                        e.edge_id, e.source_id, e.target_id, e.label, e.properties_json \
                 FROM _graph_membership AS m \
                 LEFT JOIN _graph_vertices AS v ON m.entity_type = 'vertex' AND v.vertex_id = m.entity_id \
                 LEFT JOIN _graph_edges AS e ON m.entity_type = 'edge' AND e.edge_id = m.entity_id \
                 WHERE m.graph_name = ?1 ORDER BY m.entity_type, m.entity_id",
            )?;
            let mut rows = stmt.query([name])?;
            let mut snapshot = GraphSnapshot {
                vertices: Vec::new(), edges: Vec::new(),
                label_registry_json: conn.query_row(
                    "SELECT value FROM _metadata WHERE key = ?1",
                    [format!("graph_label_registry::{name}")], |row| row.get(0),
                ).optional()?.unwrap_or_default(),
            };
            while let Some(row) = rows.next()? {
                if !exists {
                    return Err(SQLiteError::StorageBackend(format!("graph membership references unregistered graph `{name}`")));
                }
                let kind: String = row.get(0)?;
                let id = row.get::<_, i64>(1)?.cast_unsigned();
                match kind.as_str() {
                    "vertex" => {
                        if row.get::<_, Option<i64>>(2)?.is_none() {
                            return Err(SQLiteError::StorageBackend(format!("graph `{name}` references missing vertex {id}")));
                        }
                        snapshot.vertices.push(uqa_storage::GraphVertexRow {
                            vertex_id: id, label: row.get(3)?, properties_json: row.get(4)?,
                        });
                    }
                    "edge" => {
                        if row.get::<_, Option<i64>>(5)?.is_none() {
                            return Err(SQLiteError::StorageBackend(format!("graph `{name}` references missing edge {id}")));
                        }
                        snapshot.edges.push(EdgeRow {
                            edge_id: id,
                            source_id: row.get::<_, i64>(6)?.cast_unsigned(),
                            target_id: row.get::<_, i64>(7)?.cast_unsigned(),
                            label: row.get(8)?, properties_json: row.get(9)?,
                        });
                    }
                    _ => return Err(SQLiteError::StorageBackend(format!("graph `{name}` has invalid membership type `{kind}`"))),
                }
            }
            order_snapshot(&mut snapshot);
            Ok(exists.then_some(snapshot))
        })
    }

    /// Register the existence of a named graph in the catalog.
    pub fn save_named_graph(&self, name: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| graph::named_graph(snapshot, batch, name, true))?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|c| {
            let tx = c.savepoint()?;
            Self::register_named_graph_on(&tx, name)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Drop the named-graph registry row plus every membership entry
    /// that scopes a vertex or edge to this graph. Vertex / edge rows
    /// stay in `_graph_vertices` / `_graph_edges` until they go
    /// orphan; call [`Catalog::purge_orphan_graph_entities`] afterwards to
    /// collect them. The engine performs that sweep on the catalog's behalf.
    pub fn drop_named_graph(&self, name: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| graph::named_graph(snapshot, batch, name, false))?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute("DELETE FROM _named_graphs WHERE name = ?1", params![name])?;
            c.execute(
                "DELETE FROM _graph_membership WHERE graph_name = ?1",
                params![name],
            )?;
            Ok(())
        })
    }

    /// Return every persisted named graph in sorted order.
    pub fn load_named_graphs(&self) -> Result<Vec<String>> {
        if let Some(names) = self.read_native(graph::load_names)? {
            return Ok(names);
        }
        self.conn.with(|c| {
            let mut stmt = c.prepare("SELECT name FROM _named_graphs ORDER BY name")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Persist a vertex by global id, label, and JSON-encoded property map.
    pub fn save_vertex(&self, vertex_id: u64, label: &str, properties_json: &str) -> Result<()> {
        let vertex_id = vertex_id.cast_signed();
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::source(
                    snapshot,
                    batch,
                    GraphEntityKind::Vertex,
                    vertex_id,
                    Some(&[
                        ValueRef::Integer(vertex_id),
                        text(label),
                        text(properties_json),
                    ]),
                )
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO _graph_vertices (vertex_id, label, properties_json) \
                 VALUES (?1, ?2, ?3)",
                params![vertex_id, label, properties_json],
            )?;
            Ok(())
        })
    }

    /// Delete a vertex by global id.
    pub fn delete_vertex(&self, vertex_id: u64) -> Result<()> {
        let vertex_id = vertex_id.cast_signed();
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::source(snapshot, batch, GraphEntityKind::Vertex, vertex_id, None)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "DELETE FROM _graph_vertices WHERE vertex_id = ?1",
                params![vertex_id],
            )?;
            Ok(())
        })
    }

    /// Every vertex row sorted by id, returned as
    /// `(vertex_id, label, properties_json)` so the caller can rebuild each
    /// `Vertex` from typed columns and the JSON-encoded property map.
    pub fn load_vertices(&self) -> Result<Vec<(u64, String, String)>> {
        if let Some(mut rows) = self.read_native(graph::load_vertices)? {
            unsigned_order(&mut rows, |row| row.0);
            return Ok(rows);
        }
        self.conn.with(|c| {
            let mut stmt = c.prepare(
                "SELECT vertex_id, label, properties_json FROM _graph_vertices ORDER BY vertex_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, label, props) = row?;
                out.push((id.cast_unsigned(), label, props));
            }
            unsigned_order(&mut out, |row| row.0);
            Ok(out)
        })
    }

    /// Persist an edge by global id with its source and target vertices,
    /// label, and JSON-encoded property map.
    pub fn save_edge(
        &self,
        edge_id: u64,
        source_id: u64,
        target_id: u64,
        label: &str,
        properties_json: &str,
    ) -> Result<()> {
        let edge_id = edge_id.cast_signed();
        let source_id = source_id.cast_signed();
        let target_id = target_id.cast_signed();
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::source(
                    snapshot,
                    batch,
                    GraphEntityKind::Edge,
                    edge_id,
                    Some(&[
                        ValueRef::Integer(edge_id),
                        ValueRef::Integer(source_id),
                        ValueRef::Integer(target_id),
                        text(label),
                        text(properties_json),
                    ]),
                )
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO _graph_edges \
                    (edge_id, source_id, target_id, label, properties_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![edge_id, source_id, target_id, label, properties_json],
            )?;
            Ok(())
        })
    }

    /// Delete an edge by global id.
    pub fn delete_edge(&self, edge_id: u64) -> Result<()> {
        let edge_id = edge_id.cast_signed();
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::source(snapshot, batch, GraphEntityKind::Edge, edge_id, None)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "DELETE FROM _graph_edges WHERE edge_id = ?1",
                params![edge_id],
            )?;
            Ok(())
        })
    }

    /// Return every edge row in identifier order.
    pub fn load_edges(&self) -> Result<Vec<EdgeRow>> {
        if let Some(mut rows) = self.read_native(graph::load_edges)? {
            unsigned_order(&mut rows, |row| row.edge_id);
            return Ok(rows);
        }
        self.conn.with(|c| {
            let mut stmt = c.prepare(
                "SELECT edge_id, source_id, target_id, label, properties_json \
                   FROM _graph_edges ORDER BY edge_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, src, tgt, label, props) = row?;
                out.push(EdgeRow {
                    edge_id: id.cast_unsigned(),
                    source_id: src.cast_unsigned(),
                    target_id: tgt.cast_unsigned(),
                    label,
                    properties_json: props,
                });
            }
            unsigned_order(&mut out, |row| row.edge_id);
            Ok(out)
        })
    }

    /// Attach `entity_id` (a vertex when `entity_type == "vertex"`, an
    /// edge when `"edge"`) to `graph_name`. The same entity can sit in
    /// many graphs; the row is keyed by the full triple so duplicate
    /// attaches no-op.
    pub fn save_graph_membership(
        &self,
        entity_type: &str,
        entity_id: u64,
        graph_name: &str,
    ) -> Result<()> {
        let entity_id = entity_id.cast_signed();
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::membership(snapshot, batch, entity_type, entity_id, graph_name, true)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO _graph_membership \
                    (entity_type, entity_id, graph_name) \
                 VALUES (?1, ?2, ?3)",
                params![entity_type, entity_id, graph_name],
            )?;
            Ok(())
        })
    }

    /// Detach `entity_id` from `graph_name`.
    pub fn delete_graph_membership(
        &self,
        entity_type: &str,
        entity_id: u64,
        graph_name: &str,
    ) -> Result<()> {
        let entity_id = entity_id.cast_signed();
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::membership(snapshot, batch, entity_type, entity_id, graph_name, false)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "DELETE FROM _graph_membership \
                  WHERE entity_type = ?1 AND entity_id = ?2 AND graph_name = ?3",
                params![entity_type, entity_id, graph_name],
            )?;
            Ok(())
        })
    }

    /// Detach every entity from `graph_name`. Used as the prelude to a
    /// full graph drop / Cypher resync.
    pub fn delete_graph_membership_for_graph(&self, graph_name: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::lifecycle::detach(snapshot, batch, graph_name)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "DELETE FROM _graph_membership WHERE graph_name = ?1",
                params![graph_name],
            )?;
            Ok(())
        })
    }

    /// Every membership row, returned as `(entity_type, entity_id, graph_name)`.
    pub fn load_graph_memberships(&self) -> Result<Vec<(String, u64, String)>> {
        if let Some(mut rows) = self.read_native(graph::load_memberships)? {
            order_memberships(&mut rows);
            return Ok(rows);
        }
        self.conn.with(|c| {
            let mut stmt = c.prepare(
                "SELECT entity_type, entity_id, graph_name FROM _graph_membership \
                  ORDER BY graph_name, entity_type, entity_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (ty, id, graph) = row?;
                out.push((ty, id.cast_unsigned(), graph));
            }
            order_memberships(&mut out);
            Ok(out)
        })
    }

    /// Drop vertex / edge rows that no membership row still references.
    /// Run after a detach / drop to garbage-collect orphaned entities.
    pub fn purge_orphan_graph_entities(&self) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::lifecycle::purge(snapshot, batch, None, |_, _| false)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with(|c| {
            c.execute(
                "DELETE FROM _graph_vertices \
                  WHERE vertex_id NOT IN ( \
                    SELECT entity_id FROM _graph_membership WHERE entity_type = 'vertex' \
                  )",
                [],
            )?;
            c.execute(
                "DELETE FROM _graph_edges \
                  WHERE edge_id NOT IN ( \
                    SELECT entity_id FROM _graph_membership WHERE entity_type = 'edge' \
                  )",
                [],
            )?;
            Ok(())
        })
    }

    pub fn replace_named_graph(&self, graph_name: &str, snapshot: &GraphSnapshot) -> Result<()> {
        if self
            .conn
            .with_native_write(|view, batch| {
                graph::lifecycle::replace(view, batch, graph_name, snapshot)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|c| {
            let tx = c.savepoint()?;
            Self::register_named_graph_on(&tx, graph_name)?;
            tx.execute(
                "DELETE FROM _graph_membership WHERE graph_name = ?1",
                params![graph_name],
            )?;
            Self::drop_graph_path_indexes_on(&tx, graph_name)?;
            for vertex in &snapshot.vertices {
                let vertex_id = vertex.vertex_id.cast_signed();
                tx.execute(
                    "INSERT OR REPLACE INTO _graph_vertices
                        (vertex_id, label, properties_json) VALUES (?1, ?2, ?3)",
                    params![vertex_id, vertex.label, vertex.properties_json],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO _graph_membership
                        (entity_type, entity_id, graph_name) VALUES ('vertex', ?1, ?2)",
                    params![vertex_id, graph_name],
                )?;
            }
            for edge in &snapshot.edges {
                let edge_id = edge.edge_id.cast_signed();
                let source_id = edge.source_id.cast_signed();
                let target_id = edge.target_id.cast_signed();
                tx.execute(
                    "INSERT OR REPLACE INTO _graph_edges
                        (edge_id, source_id, target_id, label, properties_json)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        edge_id,
                        source_id,
                        target_id,
                        edge.label,
                        edge.properties_json
                    ],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO _graph_membership
                        (entity_type, entity_id, graph_name) VALUES ('edge', ?1, ?2)",
                    params![edge_id, graph_name],
                )?;
            }
            tx.execute(
                "INSERT OR REPLACE INTO _metadata (key, value) VALUES (?1, ?2)",
                params![
                    format!("graph_label_registry::{graph_name}"),
                    snapshot.label_registry_json
                ],
            )?;
            Self::purge_orphan_graph_entities_on(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn drop_named_graph_data(&self, graph_name: &str) -> Result<()> {
        if self
            .conn
            .with_native_write(|snapshot, batch| {
                graph::lifecycle::drop_data(snapshot, batch, graph_name)
            })?
            .is_some()
        {
            return Ok(());
        }
        self.conn.with_mut(|c| {
            let tx = c.savepoint()?;
            Self::drop_graph_path_indexes_on(&tx, graph_name)?;
            tx.execute(
                "DELETE FROM _named_graphs WHERE name = ?1",
                params![graph_name],
            )?;
            tx.execute(
                "DELETE FROM _graph_membership WHERE graph_name = ?1",
                params![graph_name],
            )?;
            tx.execute(
                "DELETE FROM _metadata WHERE key = ?1",
                params![format!("graph_label_registry::{graph_name}")],
            )?;
            Self::purge_orphan_graph_entities_on(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    pub(super) fn purge_orphan_graph_entities_on(c: &rusqlite::Connection) -> Result<()> {
        c.execute(
            "DELETE FROM _graph_vertices
              WHERE vertex_id NOT IN (
                SELECT entity_id FROM _graph_membership WHERE entity_type = 'vertex'
              )",
            [],
        )?;
        c.execute(
            "DELETE FROM _graph_edges
              WHERE edge_id NOT IN (
                SELECT entity_id FROM _graph_membership WHERE entity_type = 'edge'
              )",
            [],
        )?;
        Ok(())
    }
}
