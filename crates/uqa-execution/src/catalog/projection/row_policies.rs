//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Project the same table-owned policies into pg_policy and its public pg_policies view.

use super::{
    expression_nodes,
    helpers::rows::{bool_value, catalog_array, int_value, row, str_value},
    CatalogContext, CatalogReadView, CatalogRequest,
};
use uqa_core::Value;
use uqa_sql::{
    ast::{Expr, RowCommand},
    catalog::{roles::identity::RoleSubject, row_security::PolicyRoles},
    ResultRow, SQLError,
};

#[derive(Clone, Copy)]
pub(super) enum Projection {
    Catalog,
    View,
}

impl Projection {
    pub(super) fn rows(
        self,
        context: &CatalogContext<'_>,
        catalog: &CatalogReadView,
        request: &CatalogRequest,
    ) -> Result<Vec<ResultRow>, SQLError> {
        let snapshot = catalog.snapshot();
        let mut rows = Vec::new();
        for (relation, table) in &snapshot.tables {
            for policy in &table.row_security.policies {
                let policy_name = match self {
                    Self::Catalog => "polname",
                    Self::View => "policyname",
                };
                if !request.matches_name(policy_name, &policy.name) {
                    continue;
                }
                let predicate = |column, expression: Option<&Expr>| -> Result<Value, SQLError> {
                    let Some(expression) = expression.filter(|_| request.includes(column)) else {
                        return Ok(Value::Null);
                    };
                    let node = expression_nodes::table_predicate(
                        context, catalog, relation, table, expression,
                    )?;
                    Ok(str_value(match self {
                        Self::Catalog => node.to_string(),
                        Self::View => expression_nodes::render_with_relation(
                            &CatalogContext {
                                catalog,
                                ..*context
                            },
                            &table.columns,
                            Some(&relation.name),
                            &node.into(),
                            false,
                        )?,
                    }))
                };
                rows.push(match self {
                    Self::Catalog => {
                        let roles = match &policy.roles {
                            PolicyRoles::Public => vec![int_value(0)],
                            PolicyRoles::Roles(roles) => {
                                roles.iter().map(|role| int_value(role.oid)).collect()
                            }
                        };
                        row([
                            ("oid", int_value(i64::from(policy.oid))),
                            (policy_name, str_value(&policy.name)),
                            (
                                "polrelid",
                                int_value(i64::from(table.catalog_oids.relation)),
                            ),
                            (
                                "polcmd",
                                str_value(match policy.command {
                                    None => "*",
                                    Some(RowCommand::Select) => "r",
                                    Some(RowCommand::Insert) => "a",
                                    Some(RowCommand::Update) => "w",
                                    Some(RowCommand::Delete) => "d",
                                }),
                            ),
                            ("polpermissive", bool_value(policy.permissive)),
                            ("polroles", catalog_array(roles, "pg_policy.polroles")?),
                            ("polqual", predicate("polqual", policy.using.as_deref())?),
                            (
                                "polwithcheck",
                                predicate("polwithcheck", policy.with_check.as_deref())?,
                            ),
                        ])
                    }
                    Self::View => {
                        let names = match &policy.roles {
                            PolicyRoles::Public => vec!["public"],
                            PolicyRoles::Roles(roles) => {
                                let mut names: Vec<_> = roles
                                    .iter()
                                    .filter_map(|role| role.role_name(&snapshot.definitions.roles))
                                    .collect();
                                names.sort_unstable();
                                names.dedup();
                                names
                            }
                        };
                        row([
                            ("schemaname", str_value(&relation.schema)),
                            ("tablename", str_value(&relation.name)),
                            (policy_name, str_value(&policy.name)),
                            (
                                "permissive",
                                str_value(if policy.permissive {
                                    "PERMISSIVE"
                                } else {
                                    "RESTRICTIVE"
                                }),
                            ),
                            (
                                "roles",
                                catalog_array(
                                    names.into_iter().map(str_value).collect(),
                                    "pg_policies.roles",
                                )?,
                            ),
                            (
                                "cmd",
                                str_value(policy.command.map_or("ALL", RowCommand::sql_name)),
                            ),
                            ("qual", predicate("qual", policy.using.as_deref())?),
                            (
                                "with_check",
                                predicate("with_check", policy.with_check.as_deref())?,
                            ),
                        ])
                    }
                });
            }
        }
        Ok(rows)
    }
}
