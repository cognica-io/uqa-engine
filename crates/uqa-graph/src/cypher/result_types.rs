//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve the result type of each selected Cypher expression even when
//! the graph supplies no rows. A matched relation exposes its fields as
//! SQL values. A newly written entity is an agtype value.

use super::{
    BinaryOperator as Op, CypherClause, CypherDiagnostic, CypherExpr as Expr, CypherFunction as F,
    CypherQuery, PathElement, PathPattern, ReturnItem, UnaryOperator,
};
use std::collections::BTreeMap;
use uqa_core::agtype::CypherResultType as Type;

impl ReturnItem {
    pub(super) fn result_label(&self, position: usize) -> String {
        if let Some(alias) = &self.alias {
            return alias.clone();
        }
        match &self.expr {
            Expr::Variable(v) => v.name.clone(),
            Expr::PropertyAccess(p) => format!("{}.{}", p.variable, p.keys.join(".")),
            Expr::FunctionCall(f) => f.name.clone(),
            _ => format!("expr_{position}"),
        }
    }
}

impl PathPattern {
    // CREATE and MERGE declare relations in pattern order. At execution
    // both endpoints must exist before their edge can be inserted.
    fn declare_labels(
        &self,
        declare: &mut impl FnMut(&str, crate::LabelKind) -> Result<(), super::CypherError>,
    ) -> Result<(), super::CypherError> {
        for element in &self.elements {
            let (label, kind) = match element {
                PathElement::Node(n) => (n.labels.first(), crate::LabelKind::Vertex),
                PathElement::Rel(r) => (r.types.first(), crate::LabelKind::Edge),
            };
            if let Some(label) = label {
                declare(label, kind)?;
            }
        }
        Ok(())
    }

    pub(super) fn variables(&self) -> impl Iterator<Item = (&str, Type)> {
        self.variable
            .as_deref()
            .map(|v| (v, Type::AGType))
            .into_iter()
            .chain(self.elements.iter().filter_map(|element| match element {
                PathElement::Node(node) => node.variable.as_deref().map(|v| (v, Type::Vertex)),
                PathElement::Rel(edge) => edge.variable.as_deref().map(|v| {
                    (
                        v,
                        if edge.min_hops.is_some() {
                            Type::AGType
                        } else {
                            Type::Edge
                        },
                    )
                }),
            }))
    }
}

#[derive(Default)]
struct Scope(BTreeMap<String, Type>);

impl Scope {
    fn pattern(&mut self, pattern: &PathPattern, matched: bool) {
        for (name, ty) in pattern.variables() {
            self.0
                .entry(name.to_owned())
                .or_insert(if matched { ty } else { Type::AGType });
        }
    }

    fn expression(&self, expr: &Expr) -> Result<Type, CypherDiagnostic> {
        Ok(match expr {
            Expr::Variable(var) => self.0.get(&var.name).copied().unwrap_or(Type::AGType),
            Expr::FunctionCall(call) if matches!(call.operation, F::ID | F::StartID | F::EndID) => {
                let arg = call
                    .args
                    .first()
                    .map(|arg| self.expression(arg))
                    .transpose()?;
                match (call.operation, arg) {
                    (F::ID, Some(Type::Vertex)) | (_, Some(Type::Edge)) => Type::GraphID,
                    _ => Type::AGType,
                }
            }
            Expr::BinaryOp(op) => {
                let left = self.expression(&op.left)?;
                let right = self.expression(&op.right)?;
                match op.op {
                    Op::And|Op::Or|Op::Xor|Op::Equal|Op::NotEqual|Op::Less|Op::LessEqual|Op::Greater|Op::GreaterEqual=>Type::Boolean,
                    Op::Regex|Op::EndsWith|Op::StartsWith|Op::Contains=>Type::AGType,
                    _ if left==Type::GraphID||right==Type::GraphID=>return Err(CypherDiagnostic{
                        sqlstate:"42883",
                        message:format!("operator does not exist: {} {} {}",left.name(),op.op.symbol(),right.name()),
                        hint:Some("No operator matches the given name and argument types. You might need to add explicit type casts."),
                        detail:None,
                    }),
                    _=>Type::AGType,
                }
            }
            Expr::UnaryOp(unary) if unary.op == UnaryOperator::Not => Type::Boolean,
            Expr::InList(_) | Expr::IsNull(_) | Expr::IsNotNull(_) | Expr::ExistsPattern(_) => {
                Type::Boolean
            }
            _ => Type::AGType,
        })
    }
}

impl CypherQuery {
    /// Determine the ordered SQL result before evaluating any data changes.
    pub fn bind_result(
        &self,
        mut declare: impl FnMut(&str, crate::LabelKind) -> Result<(), super::CypherError>,
    ) -> Result<Vec<Type>, super::CypherError> {
        let mut scope = Scope::default();
        for clause in &self.clauses {
            match clause {
                CypherClause::Match(clause) => {
                    for pattern in &clause.patterns {
                        scope.pattern(pattern, true);
                    }
                }
                CypherClause::Create(clause) => {
                    for pattern in &clause.patterns {
                        pattern.declare_labels(&mut declare)?;
                        scope.pattern(pattern, false);
                    }
                }
                CypherClause::Merge(clause) => {
                    clause.pattern.declare_labels(&mut declare)?;
                    scope.pattern(&clause.pattern, false);
                }
                CypherClause::Unwind(clause) => {
                    scope.0.insert(clause.variable.clone(), Type::AGType);
                }
                CypherClause::Set(clause) => {
                    for item in &clause.items {
                        let name = match &item.target {
                            Expr::PropertyAccess(p) => &p.variable,
                            Expr::Variable(v) => &v.name,
                            _ => continue,
                        };
                        scope.0.insert(name.clone(), Type::AGType);
                    }
                }
                CypherClause::With(clause) => {
                    scope.0 = clause
                        .items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| Ok((item.result_label(i), scope.expression(&item.expr)?)))
                        .collect::<Result<_, CypherDiagnostic>>()?;
                }
                CypherClause::Return(clause) => {
                    return clause
                        .items
                        .iter()
                        .map(|i| scope.expression(&i.expr).map_err(Into::into))
                        .collect()
                }
                CypherClause::Delete(_) => {}
            }
        }
        Ok(Vec::new())
    }
}
