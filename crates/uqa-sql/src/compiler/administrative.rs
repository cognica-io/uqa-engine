//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session control, ANALYZE, EXPLAIN, TRUNCATE, and transactions.

use super::dispatch::compile_stmt;
use super::{range_var_name, NodeEnum, Result, SQLError, Statement, TransactionStmt};

fn compile_vacuum_option_value(node: &NodeEnum) -> Result<crate::ast::VacuumOptionValue> {
    use crate::ast::VacuumOptionValue;

    match node {
        NodeEnum::Boolean(value) => Ok(VacuumOptionValue::Boolean(value.boolval)),
        NodeEnum::Integer(value) => Ok(VacuumOptionValue::Integer(value.ival)),
        NodeEnum::String(value) => Ok(VacuumOptionValue::String(value.sval.clone())),
        NodeEnum::Float(value) => Ok(VacuumOptionValue::String(value.fval.clone())),
        NodeEnum::AConst(value) => match value.val.as_ref() {
            Some(pg_query::protobuf::a_const::Val::Boolval(value)) => {
                Ok(VacuumOptionValue::Boolean(value.boolval))
            }
            Some(pg_query::protobuf::a_const::Val::Ival(value)) => {
                Ok(VacuumOptionValue::Integer(value.ival))
            }
            Some(pg_query::protobuf::a_const::Val::Sval(value)) => {
                Ok(VacuumOptionValue::String(value.sval.clone()))
            }
            Some(pg_query::protobuf::a_const::Val::Fval(value)) => {
                Ok(VacuumOptionValue::String(value.fval.clone()))
            }
            _ => Err(SQLError::Internal(
                "VACUUM contains a malformed option value".into(),
            )),
        },
        _ => Err(SQLError::Internal(
            "VACUUM contains a malformed option value".into(),
        )),
    }
}

fn maintenance_options(
    nodes: &[pg_query::protobuf::Node],
) -> Result<Vec<crate::ast::VacuumOption>> {
    use crate::ast::VacuumOption;
    let mut options = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(NodeEnum::DefElem(option)) = node.node.as_ref() else {
            return Err(SQLError::Internal(
                "VACUUM contains a malformed option".into(),
            ));
        };
        let value = option
            .arg
            .as_ref()
            .and_then(|argument| argument.node.as_ref())
            .map(compile_vacuum_option_value)
            .transpose()?;
        options.push(VacuumOption {
            name: option.defname.to_ascii_lowercase(),
            value,
        });
    }

    Ok(options)
}

pub(super) fn compile_reindex(stmt: &pg_query::protobuf::ReindexStmt) -> Result<Statement> {
    use crate::ast::ReindexTarget;
    use pg_query::protobuf::ReindexObjectType as Kind;
    let relation = || {
        stmt.relation
            .as_ref()
            .map(Into::into)
            .ok_or_else(|| SQLError::Internal("REINDEX requires a relation".into()))
    };
    let database = || (!stmt.name.is_empty()).then(|| stmt.name.clone());
    let target = match stmt.kind() {
        Kind::ReindexObjectIndex => ReindexTarget::Index(relation()?),
        Kind::ReindexObjectTable => ReindexTarget::Table(relation()?),
        Kind::ReindexObjectSchema => ReindexTarget::Schema(stmt.name.clone()),
        Kind::ReindexObjectSystem => ReindexTarget::System { name: database() },
        Kind::ReindexObjectDatabase => ReindexTarget::Database { name: database() },
        Kind::Undefined => return Err(SQLError::Internal("invalid REINDEX target".into())),
    };
    let options = maintenance_options(&stmt.params)?;
    Ok(Statement::Reindex(crate::maintenance::reindex_options(
        target, options,
    )?))
}

pub(super) fn compile_cluster(stmt: &pg_query::protobuf::ClusterStmt) -> Result<Statement> {
    let options = maintenance_options(&stmt.params)?;
    Ok(Statement::Cluster(crate::ast::ClusterStmt {
        relation: stmt.relation.as_ref().map(Into::into),
        index: (!stmt.indexname.is_empty()).then(|| stmt.indexname.clone()),
        verbose: crate::maintenance::cluster_verbose(&options)?,
    }))
}

fn compile_maintenance(stmt: &pg_query::protobuf::VacuumStmt) -> Result<crate::ast::VacuumStmt> {
    use crate::ast::{VacuumStmt, VacuumTarget};
    let options = maintenance_options(&stmt.options)?;
    let mut targets = Vec::with_capacity(stmt.rels.len());
    for node in &stmt.rels {
        let Some(NodeEnum::VacuumRelation(target)) = node.node.as_ref() else {
            return Err(SQLError::Internal(
                "VACUUM contains a malformed relation".into(),
            ));
        };
        if target.oid != 0 {
            return Err(SQLError::Internal(
                "VACUUM contains an unexpected relation OID".into(),
            ));
        }
        let relation = target.relation.as_ref().ok_or_else(|| {
            SQLError::Internal("VACUUM relation is missing its table name".into())
        })?;
        if relation.relname.is_empty() {
            return Err(SQLError::Internal(
                "VACUUM relation has an empty table name".into(),
            ));
        }
        let mut columns = Vec::with_capacity(target.va_cols.len());
        for column in &target.va_cols {
            let Some(NodeEnum::String(column)) = column.node.as_ref() else {
                return Err(SQLError::Internal(
                    "VACUUM contains a malformed column name".into(),
                ));
            };
            columns.push(column.sval.clone());
        }
        targets.push(VacuumTarget {
            catalog: (!relation.catalogname.is_empty()).then(|| relation.catalogname.clone()),
            table: super::names::schema_relation_name(&relation.schemaname, &relation.relname),
            include_descendants: relation.inh,
            columns,
        });
    }

    Ok(VacuumStmt { options, targets })
}

fn transaction_characteristics(
    args: &[pg_query::protobuf::Node],
) -> Result<crate::ast::TransactionCharacteristics> {
    use crate::ast::{TransactionCharacteristics, TransactionIsolationLevel};

    let mut characteristics = TransactionCharacteristics::default();
    for arg in args {
        let Some(NodeEnum::DefElem(option)) = arg.node.as_ref() else {
            return Err(SQLError::Internal(
                "transaction mode contains a malformed option".into(),
            ));
        };
        let value = option
            .arg
            .as_ref()
            .and_then(|argument| argument.node.as_ref())
            .ok_or_else(|| SQLError::Internal("transaction mode has no value".into()))?;
        match option.defname.as_str() {
            "transaction_isolation" => {
                let NodeEnum::AConst(constant) = value else {
                    return Err(SQLError::Internal(
                        "transaction isolation has a malformed value".into(),
                    ));
                };
                let Some(pg_query::protobuf::a_const::Val::Sval(value)) = constant.val.as_ref()
                else {
                    return Err(SQLError::Internal(
                        "transaction isolation is not a string".into(),
                    ));
                };
                characteristics.isolation = Some(match value.sval.as_str() {
                    "read uncommitted" => TransactionIsolationLevel::ReadUncommitted,
                    "read committed" => TransactionIsolationLevel::ReadCommitted,
                    "repeatable read" => TransactionIsolationLevel::RepeatableRead,
                    "serializable" => TransactionIsolationLevel::Serializable,
                    other => {
                        return Err(SQLError::Internal(format!(
                            "unknown parsed transaction isolation level {other:?}"
                        )))
                    }
                });
            }
            "transaction_read_only" | "transaction_deferrable" => {
                let NodeEnum::AConst(constant) = value else {
                    return Err(SQLError::Internal(format!(
                        "{} has a malformed value",
                        option.defname
                    )));
                };
                let Some(pg_query::protobuf::a_const::Val::Ival(value)) = constant.val.as_ref()
                else {
                    return Err(SQLError::Internal(format!(
                        "{} is not a boolean integer",
                        option.defname
                    )));
                };
                let enabled = value.ival != 0;
                if option.defname == "transaction_read_only" {
                    characteristics.read_only = Some(enabled);
                } else {
                    characteristics.deferrable = Some(enabled);
                }
            }
            other => {
                return Err(SQLError::Internal(format!(
                    "unknown parsed transaction mode {other:?}"
                )))
            }
        }
    }
    Ok(characteristics)
}

/// Map `pg_query`'s `DiscardMode` enum (1=ALL, 2=PLANS, 3=SEQUENCES, 4=TEMP) to the AST's [`crate::ast::DiscardTarget`].
pub(super) fn discard_target(mode: i32) -> Result<crate::ast::DiscardTarget> {
    use crate::ast::DiscardTarget;
    match mode {
        1 => Ok(DiscardTarget::All),
        2 => Ok(DiscardTarget::Plans),
        3 => Ok(DiscardTarget::Sequences),
        4 => Ok(DiscardTarget::Temp),
        other => Err(SQLError::Internal(format!(
            "unknown DISCARD target {other}"
        ))),
    }
}

pub(super) fn compile_analyze(stmt: &pg_query::protobuf::VacuumStmt) -> Result<Statement> {
    let statement = compile_maintenance(stmt)?;
    if stmt.is_vacuumcmd {
        return Ok(Statement::Vacuum(statement));
    }
    if !statement.options.is_empty() {
        let skip_locked = crate::maintenance::analyze_skip_locked(&statement.options)?;
        return Ok(Statement::AnalyzeWithOptions {
            targets: statement.targets,
            skip_locked,
        });
    }
    // Preserve the public syntax for the database-wide and single-table forms.
    match statement.targets.as_slice() {
        [] => Ok(Statement::Analyze { table: None }),
        [target]
            if target.catalog.is_none()
                && target.include_descendants
                && target.columns.is_empty() =>
        {
            Ok(Statement::Analyze {
                table: Some(target.table.clone()),
            })
        }
        _ => Ok(Statement::AnalyzeTargets(statement.targets)),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "ordered PostgreSQL lowering preserves syntax and error precedence"
)]
pub(super) fn compile_variable_set(
    stmt: &pg_query::protobuf::VariableSetStmt,
) -> Result<Statement> {
    use pg_query::protobuf::VariableSetKind;

    match stmt.kind() {
        VariableSetKind::VarReset => {
            return Ok(Statement::ResetVariable {
                name: stmt.name.clone(),
            });
        }
        VariableSetKind::VarResetAll => return Ok(Statement::ResetAllVariables),
        VariableSetKind::VarSetDefault => {
            return Ok(Statement::SetVariable {
                name: stmt.name.clone(),
                value: String::new(),
                local: stmt.is_local,
                is_default: true,
            });
        }
        _ => {}
    }

    if matches!(stmt.kind(), VariableSetKind::VarSetMulti) {
        return match stmt.name.as_str() {
            "TRANSACTION" => Ok(Statement::Transaction(TransactionStmt::SetCharacteristics(
                transaction_characteristics(&stmt.args)?,
            ))),
            "SESSION CHARACTERISTICS" => Ok(Statement::Transaction(
                TransactionStmt::SetSessionCharacteristics(transaction_characteristics(
                    &stmt.args,
                )?),
            )),
            "TRANSACTION SNAPSHOT" => {
                let [argument] = stmt.args.as_slice() else {
                    return Err(SQLError::Internal(
                        "SET TRANSACTION SNAPSHOT requires one value".into(),
                    ));
                };
                let Some(NodeEnum::AConst(constant)) = argument.node.as_ref() else {
                    return Err(SQLError::Internal(
                        "SET TRANSACTION SNAPSHOT has a malformed value".into(),
                    ));
                };
                let Some(pg_query::protobuf::a_const::Val::Sval(value)) = constant.val.as_ref()
                else {
                    return Err(SQLError::Internal(
                        "SET TRANSACTION SNAPSHOT value is not a string".into(),
                    ));
                };
                Ok(Statement::Transaction(TransactionStmt::SetSnapshot(
                    value.sval.clone(),
                )))
            }
            other => Err(SQLError::Internal(format!(
                "unknown parsed SET MULTI target {other:?}"
            ))),
        };
    }

    use crate::semantics::parameters::arguments::{flatten_set_arguments, SetArgument};
    let mut arguments = Vec::with_capacity(stmt.args.len());
    for arg in &stmt.args {
        let node = arg
            .node
            .as_ref()
            .ok_or_else(|| SQLError::Internal("SET contains an empty argument".into()))?;
        let argument = match node {
            NodeEnum::AConst(constant) => match constant.val.as_ref() {
                Some(pg_query::protobuf::a_const::Val::Sval(value)) => {
                    SetArgument::Text(value.sval.clone())
                }
                Some(pg_query::protobuf::a_const::Val::Ival(value)) => {
                    SetArgument::Integer(i64::from(value.ival))
                }
                Some(pg_query::protobuf::a_const::Val::Fval(value)) => {
                    SetArgument::Number(value.fval.clone())
                }
                other => {
                    return Err(SQLError::Internal(format!(
                        "unrecognized SET argument {other:?}"
                    )));
                }
            },
            NodeEnum::TypeCast(cast) => {
                let Some(NodeEnum::AConst(constant)) = cast
                    .arg
                    .as_ref()
                    .and_then(|argument| argument.node.as_ref())
                else {
                    return Err(SQLError::Unsupported(
                        "SET type-cast argument must contain a literal".into(),
                    ));
                };
                let Some(pg_query::protobuf::a_const::Val::Sval(value)) = constant.val.as_ref()
                else {
                    return Err(SQLError::Unsupported(
                        "SET type-cast argument must contain a string literal".into(),
                    ));
                };
                if stmt.name.eq_ignore_ascii_case("TimeZone") {
                    let type_name = cast.type_name.as_ref().ok_or_else(|| {
                        SQLError::Internal("SET interval argument has no type".into())
                    })?;
                    let ty = super::types::compile_pg_type_name(type_name, "TimeZone")?;
                    let interval = crate::expr::cast_value(
                        &uqa_core::Value::Str(value.sval.clone()),
                        &ty.sql_name(),
                    )?;
                    SetArgument::Text(format!(
                        "INTERVAL '{}'",
                        crate::expr::value_to_string(&interval)?
                    ))
                } else {
                    SetArgument::Text(value.sval.clone())
                }
            }
            other => {
                return Err(SQLError::Internal(format!(
                    "unrecognized SET argument {other:?}"
                )));
            }
        };
        arguments.push(argument);
    }
    Ok(Statement::SetVariable {
        value: flatten_set_arguments(&stmt.name, &arguments)?,
        name: stmt.name.clone(),
        local: stmt.is_local,
        is_default: false,
    })
}

pub(super) fn compile_set_constraints(
    stmt: &pg_query::protobuf::ConstraintsSetStmt,
) -> Result<Statement> {
    let mut constraints = Vec::with_capacity(stmt.constraints.len());
    for constraint in &stmt.constraints {
        let Some(NodeEnum::RangeVar(name)) = constraint.node.as_ref() else {
            return Err(SQLError::Internal(
                "SET CONSTRAINTS contains a malformed constraint name".into(),
            ));
        };
        constraints.push(crate::ast::CatalogObjectName::from(name));
    }
    Ok(Statement::SetConstraints {
        constraints,
        deferred: stmt.deferred,
    })
}

pub(super) fn compile_explain(stmt: &pg_query::protobuf::ExplainStmt) -> Result<Statement> {
    use crate::explain::ExplainOptions;
    let body = stmt
        .query
        .as_deref()
        .ok_or_else(|| SQLError::Internal("EXPLAIN without body".into()))?;
    let options = stmt
        .options
        .iter()
        .map(|option| {
            let Some(NodeEnum::DefElem(option)) = option.node.as_ref() else {
                return Err(SQLError::Internal(
                    "EXPLAIN contains a malformed option".into(),
                ));
            };
            super::tree::definition_option(option)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Statement::Explain {
        options: ExplainOptions { options },
        body: Box::new(compile_stmt(body)?),
    })
}

pub(super) fn compile_truncate(stmt: &pg_query::protobuf::TruncateStmt) -> Result<Statement> {
    let mut tables = Vec::new();
    for relation in &stmt.relations {
        let Some(NodeEnum::RangeVar(range)) = relation.node.as_ref() else {
            return Err(SQLError::Internal(
                "TRUNCATE contains a malformed table target".into(),
            ));
        };
        tables.push(crate::ast::TruncateTarget {
            table: range_var_name(range)?,
            include_descendants: range.inh,
        });
    }
    if tables.is_empty() {
        return Err(SQLError::Internal("TRUNCATE without a table".into()));
    }
    let cascade = matches!(
        stmt.behavior(),
        pg_query::protobuf::DropBehavior::DropCascade
    );
    Ok(Statement::Truncate {
        tables,
        cascade,
        restart_identity: stmt.restart_seqs,
    })
}

pub(super) fn compile_transaction(stmt: &pg_query::protobuf::TransactionStmt) -> Result<Statement> {
    use pg_query::protobuf::TransactionStmtKind;
    let kind = match stmt.kind() {
        TransactionStmtKind::TransStmtBegin | TransactionStmtKind::TransStmtStart => {
            let characteristics = transaction_characteristics(&stmt.options)?;
            if characteristics == crate::ast::TransactionCharacteristics::default() {
                TransactionStmt::Begin
            } else {
                TransactionStmt::BeginWithCharacteristics(characteristics)
            }
        }
        TransactionStmtKind::TransStmtCommit => {
            if stmt.chain {
                TransactionStmt::CommitAndChain
            } else {
                TransactionStmt::Commit
            }
        }
        TransactionStmtKind::TransStmtRollback => {
            if stmt.chain {
                TransactionStmt::RollbackAndChain
            } else {
                TransactionStmt::Rollback
            }
        }
        TransactionStmtKind::TransStmtPrepare => TransactionStmt::Prepare(stmt.gid.clone()),
        TransactionStmtKind::TransStmtCommitPrepared => {
            TransactionStmt::CommitPrepared(stmt.gid.clone())
        }
        TransactionStmtKind::TransStmtRollbackPrepared => {
            TransactionStmt::RollbackPrepared(stmt.gid.clone())
        }
        TransactionStmtKind::TransStmtSavepoint => {
            TransactionStmt::Savepoint(stmt.savepoint_name.clone())
        }
        TransactionStmtKind::TransStmtRelease => {
            TransactionStmt::ReleaseSavepoint(stmt.savepoint_name.clone())
        }
        TransactionStmtKind::TransStmtRollbackTo => {
            TransactionStmt::RollbackToSavepoint(stmt.savepoint_name.clone())
        }
        other => {
            return Err(SQLError::Unsupported(format!("transaction kind {other:?}")));
        }
    };
    Ok(Statement::Transaction(kind))
}
