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
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::agtype::CypherResultType as Type;

impl ReturnItem {
    pub(super) fn column_names(items: &[Self]) -> Vec<String> {
        let mut columns: Vec<String> = items
            .iter()
            .enumerate()
            .map(|(i, item)| item.result_label(i))
            .collect();
        // Result rows are keyed by column name; repeated unaliased
        // labels (e.g. `RETURN size(a), size(b)`) must stay distinct
        // so later columns do not clobber earlier ones.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (i, column) in columns.iter_mut().enumerate() {
            if !seen.insert(column.clone()) {
                let mut candidate = format!("{column}_{i}");
                while !seen.insert(candidate.clone()) {
                    candidate.push('_');
                }
                *column = candidate;
            }
        }

        columns
    }

    fn result_label(&self, position: usize) -> String {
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

impl PathElement {
    fn relation(&self) -> (&[String], crate::LabelKind) {
        match self {
            Self::Node(node) => (&node.labels, crate::LabelKind::Vertex),
            Self::Rel(edge) => (&edge.types, crate::LabelKind::Edge),
        }
    }

    fn variable(&self) -> Option<&str> {
        match self {
            Self::Node(node) => node.variable.as_deref(),
            Self::Rel(edge) => edge.variable.as_deref(),
        }
    }
}

impl PathPattern {
    pub(super) fn variables(&self) -> impl Iterator<Item = &str> {
        self.variable
            .as_deref()
            .into_iter()
            .chain(self.elements.iter().filter_map(PathElement::variable))
    }
}

type Bindings = BTreeMap<String, Option<Type>>;
type Resolve<'a, T> = dyn FnMut(&str, crate::LabelKind) -> Result<T, super::CypherError> + 'a;

struct Scope<'a> {
    bindings: Bindings,
    declare: &'a mut Resolve<'a, ()>,
    exists: &'a mut Resolve<'a, bool>,
}

impl Scope<'_> {
    fn nested(&mut self) -> Scope<'_> {
        Scope {
            bindings: self.bindings.clone(),
            declare: self.declare,
            exists: self.exists,
        }
    }
    fn pattern(&mut self, pattern: &PathPattern, matched: bool) -> Result<(), super::CypherError> {
        if let Some(path) = &pattern.variable {
            self.bindings
                .entry(path.clone())
                .or_insert(Some(Type::AGType));
        }
        // A missing label is a null agtype expression. Only an existing
        // matched relation supplies the vertex or edge row descriptor.
        for element in &pattern.elements {
            let (labels, kind) = element.relation();
            if !matched {
                if let Some(name) = labels.first() {
                    (self.declare)(name, kind)?;
                }
            }
            let Some(name) = element.variable() else {
                continue;
            };
            if self.bindings.contains_key(name) {
                continue;
            }
            let mut relation = matched;
            for label in labels {
                if !relation || !(self.exists)(label, kind)? {
                    relation = false;
                    break;
                }
            }
            let ty = match element {
                PathElement::Node(_) if relation => Type::Vertex,
                PathElement::Rel(r) if relation && !r.is_variable_length() => Type::Edge,
                _ => Type::AGType,
            };
            self.bindings.insert(name.to_owned(), Some(ty));
        }
        for element in &pattern.elements {
            let properties = match element {
                PathElement::Node(node) => &node.properties,
                PathElement::Rel(rel) => &rel.properties,
            };
            for expr in properties.iter().flat_map(BTreeMap::values) {
                self.expression(expr)?;
            }
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> Result<Type, CypherDiagnostic> {
        self.bindings
            .get(name)
            .copied()
            .unwrap_or(Some(Type::AGType))
            .ok_or_else(|| CypherDiagnostic {
                sqlstate: "42702",
                message: format!("column reference \"{name}\" is ambiguous"),
                hint: None,
                detail: None,
            })
    }

    fn expression(&mut self, expr: &Expr) -> Result<Type, super::CypherError> {
        Ok(match expr {
            Expr::Variable(var) => self.lookup(&var.name)?,
            Expr::PropertyAccess(p) => {
                self.lookup(&p.variable)?;
                Type::AGType
            }
            Expr::FunctionCall(call) => {
                let mut types = call.args.iter().map(|arg| self.expression(arg));
                let arg = types.next().transpose()?;
                for other in types {
                    other?;
                }
                match (call.operation, arg) {
                    (F::Cast(cast), _) => cast.output(),
                    (F::ID, Some(Type::Vertex))
                    | (F::ID | F::StartID | F::EndID, Some(Type::Edge)) => Type::GraphID,
                    _ => Type::AGType,
                }
            }
            Expr::BinaryOp(op) => {
                let left = self.expression(&op.left)?;
                let right = self.expression(&op.right)?;
                match op.op {
                    Op::And
                    | Op::Or
                    | Op::Xor
                    | Op::Equal
                    | Op::NotEqual
                    | Op::Less
                    | Op::LessEqual
                    | Op::Greater
                    | Op::GreaterEqual => Type::Boolean,
                    Op::Regex | Op::EndsWith | Op::StartsWith | Op::Contains => Type::AGType,
                    _ if left == Type::GraphID || right == Type::GraphID => {
                        return Err(CypherDiagnostic {
                            sqlstate: "42883",
                            message: format!(
                                "operator does not exist: {} {} {}",
                                left.name(),
                                op.op.symbol(),
                                right.name()
                            ),
                            hint: Some(
                                "No operator matches the given name and argument types. You might need to add explicit type casts.",
                            ),
                            detail: None,
                        }.into());
                    }
                    _ => Type::AGType,
                }
            }
            Expr::ListComprehension(list) => {
                self.expression(&list.list_expr)?;
                let mut local = self.nested();
                local
                    .bindings
                    .insert(list.variable.clone(), Some(Type::AGType));
                for child in list.filter.iter().chain(&list.map_expr) {
                    local.expression(child)?;
                }
                Type::AGType
            }
            Expr::ExistsPattern(path) => {
                self.nested().pattern(path, true)?;
                Type::Boolean
            }
            _ => {
                expr.try_for_each_child(|child| self.expression(child).map(drop))?;
                match expr {
                    Expr::UnaryOp(unary) if unary.op == UnaryOperator::Not => Type::Boolean,
                    Expr::InList(_) | Expr::IsNull(_) | Expr::IsNotNull(_) => Type::Boolean,
                    _ => Type::AGType,
                }
            }
        })
    }

    fn projection(
        &mut self,
        items: &[ReturnItem],
        order: Option<&[super::OrderByItem]>,
        skip: Option<&Expr>,
        limit: Option<&Expr>,
        with: bool,
    ) -> Result<(Bindings, Vec<Type>), super::CypherError> {
        let mut output = Bindings::new();
        let mut types = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let ty = self.expression(&item.expr)?;
            if with && item.alias.is_none() && !matches!(item.expr, Expr::Variable(_)) {
                return Err(CypherDiagnostic {
                    sqlstate: "42601",
                    message: "expression item must be aliased".into(),
                    detail: None,
                    hint: Some("Items can be aliased by using AS."),
                }
                .into());
            }
            if with || order.is_some() {
                output
                    .entry(item.result_label(i))
                    .and_modify(|t| *t = None)
                    .or_insert(Some(ty));
            }
            types.push(ty);
        }
        if let Some(order) = order {
            let mut ordering = self.nested();
            ordering.bindings.extend(output.clone());
            for key in order {
                ordering.expression(&key.expr)?;
            }
        }
        for bound in skip.into_iter().chain(limit) {
            self.expression(bound)?;
        }
        Ok((output, types))
    }
}

impl CypherQuery {
    /// Determine the ordered SQL result before evaluating any data changes.
    pub fn bind_result(
        &self,
        mut declare: impl FnMut(&str, crate::LabelKind) -> Result<(), super::CypherError>,
        mut exists: impl FnMut(&str, crate::LabelKind) -> Result<bool, super::CypherError>,
    ) -> Result<Vec<Type>, super::CypherError> {
        let mut scope = Scope {
            bindings: Bindings::new(),
            declare: &mut declare,
            exists: &mut exists,
        };
        for clause in &self.clauses {
            match clause {
                CypherClause::Match(clause) => {
                    for pattern in &clause.patterns {
                        scope.pattern(pattern, true)?;
                    }
                    if let Some(filter) = &clause.r#where {
                        scope.expression(filter)?;
                    }
                }
                CypherClause::Create(clause) => {
                    for pattern in &clause.patterns {
                        scope.pattern(pattern, false)?;
                    }
                }
                CypherClause::Merge(clause) => {
                    scope.pattern(&clause.pattern, false)?;
                    for item in clause
                        .on_create_set
                        .iter()
                        .chain(&clause.on_match_set)
                        .flatten()
                    {
                        scope.expression(&item.target)?;
                        scope.expression(&item.value)?;
                    }
                }
                CypherClause::Unwind(clause) => {
                    scope.expression(&clause.expr)?;
                    scope
                        .bindings
                        .insert(clause.variable.clone(), Some(Type::AGType));
                }
                CypherClause::Set(clause) => {
                    for item in &clause.items {
                        scope.expression(&item.value)?;
                        let name = match &item.target {
                            Expr::PropertyAccess(p) => &p.variable,
                            Expr::Variable(v) => &v.name,
                            _ => continue,
                        };
                        scope.bindings.insert(name.clone(), Some(Type::AGType));
                    }
                }
                CypherClause::With(clause) => {
                    scope.bindings = scope
                        .projection(
                            &clause.items,
                            clause.order_by.as_deref(),
                            clause.skip.as_ref(),
                            clause.limit.as_ref(),
                            true,
                        )?
                        .0;
                    if let Some(filter) = &clause.r#where {
                        scope.expression(filter)?;
                    }
                }
                CypherClause::Return(clause) => {
                    return Ok(scope
                        .projection(
                            &clause.items,
                            clause.order_by.as_deref(),
                            clause.skip.as_ref(),
                            clause.limit.as_ref(),
                            false,
                        )?
                        .1)
                }
                CypherClause::Delete(clause) => {
                    for expr in &clause.expressions {
                        scope.expression(expr)?;
                    }
                }
            }
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cypher::{parse_cypher, CypherError};

    fn bind(query: &str) -> Result<Vec<Type>, CypherError> {
        parse_cypher(query)
            .unwrap()
            .bind_result(|_, _| Ok(()), |_, _| Ok(true))
    }

    #[test]
    fn missing_labels_do_not_supply_row_descriptors_to_nested_bindings() {
        let query = parse_cypher("MATCH (n:Unknown) WITH n AS v RETURN id(v)").unwrap();
        let result = query
            .bind_result(|_, _| unreachable!(), |_, _| Ok(false))
            .unwrap();
        assert_eq!(result, [Type::AGType]);
        let result = query
            .bind_result(|_, _| unreachable!(), |_, _| Ok(true))
            .unwrap();
        assert_eq!(result, [Type::GraphID]);
    }

    #[test]
    fn both_relationship_bounds_select_edge_lists() {
        for hops in ["*..2", "*1..2", "*", "*1"] {
            assert_eq!(
                bind(&format!("MATCH ()-[r:Link{hops}]->() RETURN r")).unwrap(),
                [Type::AGType]
            );
        }
        assert_eq!(
            bind("MATCH ()-[r:Link]->() RETURN r").unwrap(),
            [Type::Edge]
        );
    }

    #[test]
    fn graphid_operators_bind_before_nested_or_empty_projections() {
        for tail in [
            "RETURN abs(id(n)+1)",
            "RETURN (id(n)+1) IS NULL",
            "RETURN NOT (id(n)+1 = 0)",
            "RETURN [id(n)+1]",
            "RETURN 0 IN [id(n)+1]",
            "RETURN CASE WHEN true THEN 1 ELSE id(n)+1 END",
            "WHERE id(n)+1 > 0 RETURN id(n)",
            "WITH id(n) AS x RETURN abs(x+1) LIMIT 0",
            "RETURN n.i ORDER BY id(n)+1",
        ] {
            let query = format!("MATCH (n:Item) {tail}");
            let Err(CypherError::Diagnostic(error)) = bind(&query) else {
                panic!("expected diagnostic for {query}")
            };
            assert_eq!(error.sqlstate, "42883", "{query}");
            assert_eq!(error.message, "operator does not exist: graphid + agtype");
        }
    }

    #[test]
    fn with_aliases_define_the_next_scope() {
        for (projection, code) in [
            ("WITH id(n), id(n) RETURN id_1", "42601"),
            ("WITH n.i RETURN i", "42601"),
            ("WITH n, n RETURN n", "42702"),
            ("WITH id(n) AS k, id(n) AS k RETURN k", "42702"),
        ] {
            let query = format!("MATCH (n:Item) {projection}");
            let Err(CypherError::Diagnostic(error)) = bind(&query) else {
                panic!("expected diagnostic for {query}")
            };
            assert_eq!(error.sqlstate, code, "{query}");
        }
        assert_eq!(
            bind("MATCH (n:Item) WITH id(n) AS id_1 RETURN id_1").unwrap(),
            [Type::GraphID]
        );
    }
}
