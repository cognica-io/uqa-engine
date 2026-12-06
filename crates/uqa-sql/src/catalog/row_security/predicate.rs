//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Definition-time range identities of a policy predicate and its `PostgreSQL` catalog representation.

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uqa_core::RelationIdentity;

use crate::ast::Expr;
use crate::catalog::dependencies::ObjectAddress;
use crate::catalog::node_tree::{
    expressions::{ExpressionContext, ExpressionRelations, StoredRangeRelation},
    parse, Field,
};
use crate::{ColumnType, SQLError};

mod execution;
pub use execution::PolicyRowBinding;

/// The relation selected at definition and the live names in its physical attribute slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRange {
    pub name: String,
    pub relation_oid: u32,
    pub columns: Vec<Option<String>>,
}

impl PolicyRange {
    fn capture(name: &str, relation: &StoredRangeRelation) -> Self {
        let descriptor = &relation.descriptor;
        Self {
            name: name.into(),
            relation_oid: descriptor.relation_oid,
            columns: descriptor
                .physical_attributes()
                .map(|field| field.map(|attribute| attribute.name.clone()))
                .collect(),
        }
    }
}

/// The catalog exposes the analyzed node captured by CREATE or ALTER POLICY for the lifetime of this expression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredPolicyPredicate {
    pub expression: Expr,
    pub catalog_node: String,
    pub owner: PolicyRange,
    /// Physical FROM items in stored syntax order. Local CTE references have no catalog identity.
    pub sources: Vec<PolicyRange>,
    /// Distinct addresses selected in the defining snapshot, including OID alias constants whose targets existed there.
    pub dependencies: Vec<ObjectAddress>,
}

impl StoredPolicyPredicate {
    pub fn reads_own_tuple_header(&self) -> bool {
        use crate::schema::columns::SystemAttribute;
        SystemAttribute::ROW_ATTRIBUTES
            .into_iter()
            .any(|attribute| {
                attribute != SystemAttribute::TableOID
                    && self.dependencies.contains(&ObjectAddress::column(
                        self.owner.relation_oid,
                        i32::from(attribute as i16),
                    ))
            })
    }

    /// Capture physical ranges in the same catalog lookups that produce the node's OIDs and attribute numbers.
    pub fn bind<C: ExpressionRelations + crate::catalog::node_tree::ExpressionDependencyCatalog>(
        mut expression: Expr,
        owner: &RelationIdentity,
        context: &ExpressionContext<'_>,
        relations: &C,
    ) -> Result<Self, SQLError> {
        let name = owner.qualified_name();
        let owner = PolicyRange::capture(&name, &relations.range_relation(&name)?);
        let capture = PolicyRelations {
            relations,
            sources: RefCell::default(),
        };
        let node = Field::Node(context.expression_with_relations(
            &expression,
            Some(&ColumnType::Boolean),
            &capture,
        )?);
        let dependencies = node.dependencies(Some(owner.relation_oid), relations)?;
        let selected = capture.sources.into_inner();
        let mut sources = Vec::new();
        crate::catalog::stored_ast::visit_expression_sources(
            &mut expression,
            &uqa_core::memory::ProductionControl::uncontrolled(),
            &mut |source| {
                if let crate::ast::FromClause::Table { name, .. } = source {
                    sources.push(
                        selected
                            .get(name)
                            .ok_or_else(|| {
                                SQLError::Internal(format!(
                                    "missing catalog identity for stored policy range {name}"
                                ))
                            })?
                            .clone(),
                    );
                }
                Ok(())
            },
        )?;
        Ok(Self {
            expression,
            catalog_node: node.to_string(),
            owner,
            sources,
            dependencies,
        })
    }

    pub fn node(&self) -> Result<Field, SQLError> {
        parse(&self.catalog_node)
    }
}

struct PolicyRelations<'a> {
    relations: &'a dyn ExpressionRelations,
    sources: RefCell<BTreeMap<String, PolicyRange>>,
}

impl ExpressionRelations for PolicyRelations<'_> {
    fn range_relation(&self, name: &str) -> Result<StoredRangeRelation, SQLError> {
        let relation = self.relations.range_relation(name)?;
        let mut sources = self.sources.borrow_mut();
        if !sources.contains_key(name) {
            sources.insert(name.into(), PolicyRange::capture(name, &relation));
        }
        Ok(relation)
    }
}
