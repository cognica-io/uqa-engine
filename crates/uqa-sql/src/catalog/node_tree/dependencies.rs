//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Object identities selected by a stored expression, in the defining statement’s catalog.

use super::{
    invalid, list, number_list, select::range_index, types::SelectedField, values::prefix, Field,
    Node,
};
use crate::catalog::{
    dependencies::{
        ObjectAddress, COLLATION_CLASS, CONSTRAINT_CLASS, OPERATOR_CLASS, OPFAMILY_CLASS,
        PROCEDURE_CLASS, RELATION_CLASS, TYPE_CLASS,
    },
    type_metadata::builtin_scalar_type,
};
use crate::{ColumnType, SQLError};
use pg_query::protobuf::RteKind;

/// Identity lookups needed when an expression first becomes a stored catalog definition.
pub trait ExpressionDependencyCatalog {
    fn dependency_type(&self, oid: u32) -> Result<Option<ColumnType>, SQLError>;
    fn oid_alias_target_exists(&self, target: ObjectAddress) -> Result<bool, SQLError>;
}

impl Field {
    pub(in crate::catalog) fn dependencies(
        &self,
        owner: Option<u32>,
        catalog: &dyn ExpressionDependencyCatalog,
    ) -> Result<Vec<ObjectAddress>, SQLError> {
        let mut walker = References {
            ranges: vec![owner.into_iter().map(Some).collect()],
            addresses: Vec::new(),
            catalog,
        };
        walker.walk(self, 0)?;
        Ok(ObjectAddress::distinct_references(walker.addresses))
    }
}

struct References<'a> {
    ranges: Vec<Vec<Option<u32>>>,
    addresses: Vec<ObjectAddress>,
    catalog: &'a dyn ExpressionDependencyCatalog,
}

impl References<'_> {
    fn walk(&mut self, expression: &Field, depth: usize) -> Result<(), SQLError> {
        expression.visit_query_nodes(depth, &mut |node, depth| self.node(node, depth))
    }

    fn add(&mut self, class: u32, oid: u32) {
        if oid != 0 {
            self.addresses.push(ObjectAddress::whole(class, oid));
        }
    }

    fn node(&mut self, node: &Node, depth: usize) -> Result<bool, SQLError> {
        match node.kind.as_str() {
            "QUERY" => {
                let frame = list(node, "rtable")?
                    .iter()
                    .map(|entry| relation_oid(entry.as_node()?))
                    .collect::<Result<Vec<_>, _>>()?;
                for oid in frame.iter().flatten() {
                    self.add(RELATION_CLASS, *oid);
                }
                self.ranges.truncate(depth + 1);
                self.ranges.push(frame);
                for oid in number_list(node, "constraintDeps", "o")? {
                    self.add(CONSTRAINT_CLASS, oid);
                }
            }
            "VAR" => self.variable(node, depth)?,
            "RANGETBLENTRY" if node.native_enum::<RteKind>("rtekind")? == RteKind::RteJoin => {
                // Merged USING columns can contain coercions. The remaining aliases include
                // unused input columns and the query's actual variables carry their addresses.
                let merged = usize::try_from(node.integer("joinmergedcols")?)
                    .map_err(|_| invalid("invalid merged column count"))?;
                let aliases = list(node, "joinaliasvars")?
                    .get(..merged)
                    .ok_or_else(|| invalid("invalid merged column count"))?;
                for alias in aliases {
                    self.walk(alias, depth)?;
                }
                return Ok(false);
            }
            "CONST" => self.constant(node)?,
            "PARAM" => {
                self.add(TYPE_CLASS, node.oid("paramtype")?);
                self.add(COLLATION_CLASS, node.oid("paramcollid")?);
            }
            "FUNCEXPR" => self.add(PROCEDURE_CLASS, node.oid("funcid")?),
            "AGGREF" => self.add(PROCEDURE_CLASS, node.oid("aggfnoid")?),
            "OPEXPR" | "DISTINCTEXPR" | "NULLIFEXPR" | "SCALARARRAYOPEXPR" => {
                self.add(OPERATOR_CLASS, node.oid("opno")?);
            }
            "ROWCOMPAREEXPR" => {
                for oid in number_list(node, "opnos", "o")? {
                    self.add(OPERATOR_CLASS, oid);
                }
                for oid in number_list(node, "opfamilies", "o")? {
                    self.add(OPFAMILY_CLASS, oid);
                }
            }
            "SORTGROUPCLAUSE" => {
                self.add(OPERATOR_CLASS, node.oid("eqop")?);
                self.add(OPERATOR_CLASS, node.oid("sortop")?);
            }
            "FIELDSELECT" => {
                let field = SelectedField::read(node)?;
                let ty = self.catalog.dependency_type(field.input_type)?;
                if let Some(row) = super::types::composite_type(ty.as_ref()) {
                    self.addresses.push(ObjectAddress::column(
                        row.relation_oid,
                        i32::from(field.number),
                    ));
                } else {
                    self.add(TYPE_CLASS, field.result_type);
                }
                self.add(COLLATION_CLASS, field.collation);
            }
            "SUBSCRIPTINGREF" => {
                let result = node.oid("refrestype")?;
                if result != node.oid("refcontainertype")? && result != node.oid("refelemtype")? {
                    self.add(TYPE_CLASS, result);
                }
            }
            "RELABELTYPE" | "COERCEVIAIO" | "ARRAYCOERCEEXPR" => {
                self.add(TYPE_CLASS, node.oid("resulttype")?);
                self.add(COLLATION_CLASS, node.oid("resultcollid")?);
            }
            "COERCETODOMAIN" => self.add(TYPE_CLASS, node.oid("resulttype")?),
            "COLLATEEXPR" => self.add(COLLATION_CLASS, node.oid("collOid")?),
            "ROWEXPR" => self.add(TYPE_CLASS, node.oid("row_typeid")?),
            _ => {}
        }
        Ok(true)
    }

    fn variable(&mut self, node: &Node, depth: usize) -> Result<(), SQLError> {
        let levels = usize::try_from(node.integer("varlevelsup")?)
            .map_err(|_| invalid("invalid variable query depth"))?;
        let scope = depth
            .checked_sub(levels)
            .and_then(|index| self.ranges.get(index))
            .ok_or_else(|| invalid("invalid variable query depth"))?;
        let index = range_index(node.integer("varno")?)?;
        let relation = scope
            .get(index)
            .ok_or_else(|| invalid("invalid stored range table index"))?;
        let attribute = i16::try_from(node.integer("varattno")?)
            .map_err(|_| invalid("invalid physical attribute number"))?;
        if let Some(oid) = relation {
            if attribute != 0 {
                self.addresses
                    .push(ObjectAddress::column(*oid, i32::from(attribute)));
            }
        }
        Ok(())
    }

    fn constant(&mut self, node: &Node) -> Result<(), SQLError> {
        let oid = node.oid("consttype")?;
        self.add(TYPE_CLASS, oid);
        self.add(COLLATION_CLASS, node.oid("constcollid")?);
        if node.boolean("constisnull")? {
            return Ok(());
        }
        let Some(ty) = builtin_scalar_type(oid) else {
            return Ok(());
        };
        if ty == &ColumnType::Regrole {
            return Err(crate::catalog::regrole_dependencies::regrole_constant_error());
        }
        if let Some(class) = ObjectAddress::oid_alias_class(ty) {
            let Field::Datum { bytes, .. } = node.field("constvalue")? else {
                return Err(invalid("OID alias constant has no Datum"));
            };
            let oid = u32::from_le_bytes(prefix(bytes)?);
            let target = ObjectAddress::whole(class, oid);
            if oid != 0 && self.catalog.oid_alias_target_exists(target)? {
                self.add(class, oid);
            }
        }
        Ok(())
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
