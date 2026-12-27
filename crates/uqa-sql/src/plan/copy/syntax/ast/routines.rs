//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Copying, Result, SyntaxCopy};
use crate::plan::copy::{stored_routine::HeaderCopy, HeaderText};

syntax_enum!(observe crate::ast::RoutineSupport {Unresolved(name),Builtin(oid)});

syntax_enum!(observe crate::catalog::languages::RoutineLanguage {
    Internal, C, SQL, PLpgSQL, Unresolved(name)
});

impl crate::ast::CreateFunction {
    pub(in crate::plan::copy) fn copy_definition_with(
        &self,
        copying: &mut Copying<'_>,
        header: HeaderCopy,
        params: impl FnOnce(&mut Copying<'_>) -> Result<Vec<crate::ast::FunctionParam>>,
        body: impl FnOnce(&mut Copying<'_>) -> Result<crate::ast::FunctionBody>,
    ) -> Result<Self> {
        macro_rules! field {
            ($name:ident) => {
                copying.field(stringify!($name), |child| self.$name.copy_syntax(child))?
            };
        }
        macro_rules! header_field {
            ($name:ident, $timing:ident) => {
                copying.field(stringify!($name), |child| {
                    header.project(&self.$name, child, HeaderText::$timing)
                })?
            };
        }
        copying.check()?;
        Ok(Self {
            object_id: field!(object_id),
            catalog_revision: field!(catalog_revision),
            catalog_oid: field!(catalog_oid),
            name: header_field!(name, BeforeBody),
            or_replace: field!(or_replace),
            is_procedure: field!(is_procedure),
            params: copying.field("params", params)?,
            returns: header_field!(returns, BeforeBody),
            return_type_reference: header_field!(return_type_reference, BeforeBody),
            return_written_type: header_field!(return_written_type, BeforeBody),
            language: header_field!(language, BeforeBody),
            body: copying.field("body", body)?,
            body_origin: copying.field("body_origin", |child| {
                syntax_field!(child, self.body_origin, None)
            })?,
            sql_body_form: field!(sql_body_form),
            creation_search_path: copying.field("creation_search_path", |child| {
                header.copy(&self.creation_search_path, child)
            })?,
            volatility: field!(volatility),
            strict: field!(strict),
            owner: field!(owner),
            security: field!(security),
            parallel: field!(parallel),
            support: header_field!(support, WhenSelected),
            cost: field!(cost),
            rows: field!(rows),
            config: copying.field("config", |child| header.copy(&self.config, child))?,
            config_actions: header_field!(config_actions, WhenSelected),
            attribute_clauses: header_field!(attribute_clauses, WhenSelected),
            transform_type_oids: copying.field("transform_type_oids", |child| {
                header.copy(&self.transform_type_oids, child)
            })?,
            execute_acl: copying.field("execute_acl", |child| {
                self.execute_acl
                    .as_ref()
                    .map(|acl| header.copy(acl, child))
                    .transpose()
            })?,
        })
    }
}
impl SyntaxCopy for crate::ast::CreateFunction {
    fn copy_syntax(&self, copying: &mut Copying<'_>) -> Result<Self> {
        self.copy_definition_with(
            copying,
            HeaderCopy::Inline,
            |child| self.params.copy_syntax(child),
            |child| self.body.copy_syntax(child),
        )
    }
}

uqa_sql_types::observe_syntax!(struct crate::ast::CreateFunction {
    object_id, catalog_revision, catalog_oid, name, or_replace, is_procedure,
    params, returns, return_type_reference, return_written_type, language, body,
    body_origin, sql_body_form, creation_search_path, volatility, strict, owner,
    security, parallel, support, cost, rows, config, config_actions,
    attribute_clauses, transform_type_oids, execute_acl
});

syntax_struct!(observe crate::ast::DropFunctionItem { name, arg_types });

syntax_struct!(observe crate::ast::DropFunctionStmt {
    is_procedure,
    if_exists,
    cascade,
    items
});

syntax_enum!(crate::catalog::extensions::TypeFunction {
    Input,
    Output,
    Receive,
    Send
});
syntax_struct!(observe crate::ast::BoundTypeFunction { contract, export, operation });
syntax_struct!(observe crate::ast::ExternalFunction { module, symbol, binding });
syntax_enum!(observe crate::ast::FunctionBody {
    Source(value0),
    Statements(value0),
    External(value0)
});

native_struct!(observe crate::ast::FunctionParam {
    name,
    type_name,
    type_reference,
    written_type,
    mode,
    default,
    default_type
});

syntax_enum!(observe crate::ast::FunctionParamMode {
    In,
    Out,
    InOut,
    Variadic,
    Table
});

syntax_enum!(observe crate::ast::FunctionReturns {
    None,
    Scalar { type_name },
    SetOf { type_name },
    Table
});

syntax_enum!(observe crate::ast::FunctionVolatility {
    Immutable,
    Stable,
    Volatile
});

native_struct!(observe crate::ast::RoutineColumnTypeReference {
    schema,
    relation,
    column
});

native_enum!(observe crate::ast::RoutineDefaultType {
    Concrete(value0),
    Polymorphic(value0)
});

syntax_enum!(observe crate::ast::SQLBodyForm { Return, Atomic });

syntax_struct!(observe crate::ast::RoutineTarget {
    name,
    arg_types,
    arg_type_references
});
