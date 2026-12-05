//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical table and column addresses in an analyzed expression with an enclosing relation.

use super::{invalid, list, select::range_index, Field, Node};
use crate::catalog::dependencies::{ObjectAddress, RELATION_CLASS};
use crate::SQLError;
use pg_query::protobuf::RteKind;

impl Field {
    pub(in crate::catalog) fn visit_relation_dependencies(
        &self,
        owner: u32,
        mut visit: impl FnMut(ObjectAddress),
    ) -> Result<(), SQLError> {
        let mut ranges = vec![vec![Some(owner)]];
        self.visit_query_nodes(0, &mut |node, depth| {
            match node.kind.as_str() {
                "QUERY" => {
                    let frame = list(node, "rtable")?
                        .iter()
                        .map(|entry| relation_oid(entry.as_node()?))
                        .collect::<Result<Vec<_>, _>>()?;
                    for oid in frame.iter().flatten() {
                        visit(ObjectAddress::whole(RELATION_CLASS, *oid));
                    }
                    ranges.truncate(depth + 1);
                    ranges.push(frame);
                }
                "VAR" => {
                    let levels = usize::try_from(node.integer("varlevelsup")?)
                        .map_err(|_| invalid("invalid variable query depth"))?;
                    let scope = depth
                        .checked_sub(levels)
                        .and_then(|index| ranges.get(index))
                        .ok_or_else(|| invalid("invalid variable query depth"))?;
                    let index = range_index(node.integer("varno")?)?;
                    let relation = scope
                        .get(index)
                        .ok_or_else(|| invalid("invalid stored range table index"))?;
                    let attribute = i16::try_from(node.integer("varattno")?)
                        .map_err(|_| invalid("invalid physical attribute number"))?;
                    if let Some(oid) = relation {
                        if attribute != 0 {
                            visit(ObjectAddress::column(*oid, i32::from(attribute)));
                        }
                    }
                }
                // A join's alias list describes even unused columns. Its inputs occur in the
                // join condition and selected variables with their physical range indexes.
                "RANGETBLENTRY" if node.native_enum::<RteKind>("rtekind")? == RteKind::RteJoin => {
                    return Ok(false)
                }
                _ => {}
            }
            Ok(true)
        })
    }
}

fn relation_oid(entry: &Node) -> Result<Option<u32>, SQLError> {
    if entry.kind != "RANGETBLENTRY" {
        return Err(invalid("expected a range table entry"));
    }
    if entry.native_enum::<RteKind>("rtekind")? != RteKind::RteRelation {
        return Ok(None);
    }
    let oid = u32::try_from(entry.integer("relid")?)
        .ok()
        .filter(|oid| *oid != 0)
        .ok_or_else(|| invalid("invalid range table relation OID"))?;
    Ok(Some(oid))
}
