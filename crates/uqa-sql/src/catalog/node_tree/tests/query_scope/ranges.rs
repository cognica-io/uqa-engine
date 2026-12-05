//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{deparse, parse, reference};
use crate::SQLError;

struct Catalog<'a> {
    reference: &'a serde_json::Value,
    attached: Option<&'a str>,
}

impl deparse::ExpressionNames for Catalog<'_> {
    fn enclosing_relation(&self) -> Option<&str> {
        self.attached
    }

    fn column(&self, attribute: i64) -> Result<String, SQLError> {
        if self.attached.is_some() && attribute == 1 {
            Ok("id".into())
        } else {
            Err(SQLError::UnknownColumn(attribute.to_string()))
        }
    }

    fn range_relation(&self, oid: i64) -> Result<deparse::RangeRelation, SQLError> {
        for (name, value) in self.reference["tables"].as_object().unwrap() {
            if value.as_str().unwrap().parse::<i64>().unwrap() == oid {
                return Ok(deparse::RangeRelation {
                    identity: uqa_core::RelationIdentity::new("public", name),
                    columns: vec![(1, "id".into())],
                    visible: true,
                });
            }
        }
        Err(SQLError::UnknownTable(oid.to_string()))
    }

    fn routine(&self, oid: i64) -> Result<Vec<String>, SQLError> {
        deparse::ExpressionNames::routine(&super::super::Routines, oid)
    }

    fn type_name(&self, oid: i64, modifier: i64) -> Result<String, SQLError> {
        for (name, value) in self.reference["row_types"].as_object().unwrap() {
            if value.as_str().unwrap().parse::<i64>().unwrap() == oid {
                return Ok(crate::expr::quote_ident(name));
            }
        }
        deparse::ExpressionNames::type_name(&super::super::Routines, oid, modifier)
    }
}

#[test]
fn current_and_enclosing_ranges_resolve_each_postgresql_var() {
    let reference = reference();
    for case in reference["range_queries"].as_array().unwrap() {
        let field = parse(case["node"].as_str().unwrap()).unwrap();
        let sql = case["expression"].as_str().unwrap();
        for (pretty, key) in [(false, "sql"), (true, "pretty")] {
            let catalog = Catalog {
                reference: &reference,
                attached: Some("entries"),
            };
            assert_eq!(
                deparse::expression(&field, &catalog, pretty).unwrap(),
                case[key].as_str().unwrap(),
                "{sql}"
            );
        }
        if let Some(expected) = case["without_relation"].as_str() {
            let catalog = Catalog {
                reference: &reference,
                attached: None,
            };
            assert_eq!(
                deparse::expression(&field, &catalog, false).unwrap(),
                expected,
                "{sql}"
            );
        }
    }
}
