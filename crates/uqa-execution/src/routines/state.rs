//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Interpreter activation state, expression binding, and routine lifecycle.

use uqa_sql::catalog::languages::RoutineLanguage;
use uqa_sql::plpgsql::{PLpgSQLDatum, PLpgSQLPromise};

use super::{
    cast_value_from, coercion_type_name, BTreeSet, ColumnType, CreateFunction, DatumResolver, Flow,
    HashMap, Interpreter, PLpgSQLBlock, PLpgSQLExpression, PLpgSQLFunction, PLpgSQLStatement,
    RoutineContext, RoutineOutcome, SQLError, SQLResult, Value,
};

impl<'a> Interpreter<'a> {
    /// Retain the activation record outside the native stack of nested routine calls.
    pub fn new(
        services: RoutineContext<'a>,
        def: &'a CreateFunction,
        parsed: &'a PLpgSQLFunction,
        bound: Vec<Value>,
    ) -> Result<Box<Self>, SQLError> {
        services
            .statements
            .load_language_library(&RoutineLanguage::PLpgSQL);
        let datums = &parsed.datums;
        if datums.len() < def.params.len() {
            return Err(SQLError::Internal(
                "PL/pgSQL datum table is smaller than the parameter list".into(),
            ));
        }
        let signature_arity = def.signature_arity();
        if bound.len() != signature_arity {
            return Err(SQLError::Internal(format!(
                "PL/pgSQL routine `{}` received {} bound arguments for a signature of {signature_arity}",
                def.name,
                bound.len()
            )));
        }
        let loop_vars: BTreeSet<usize> = parsed.loop_local_variable_datums();
        let cursor_arguments: BTreeSet<usize> = parsed.cursor_argument_datums();
        let block_variables = parsed.block_variable_datums();
        let mut bindings: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, datum) in datums.iter().enumerate() {
            if loop_vars.contains(&idx)
                || cursor_arguments.contains(&idx)
                || block_variables.contains(&idx)
            {
                continue;
            }
            if let Some(name) = datum.name() {
                if !name.is_empty() {
                    bindings.entry(name.to_string()).or_default().push(idx);
                }
            }
        }
        let mut out_datums = Vec::new();
        for (idx, param) in def.params.iter().enumerate() {
            if matches!(
                param.mode,
                uqa_sql::ast::FunctionParamMode::Out
                    | uqa_sql::ast::FunctionParamMode::InOut
                    | uqa_sql::ast::FunctionParamMode::Table
            ) {
                out_datums.push(idx);
            }
        }
        let planning = services.planning_resources()?;
        let preparations =
            services
                .statements
                .plpgsql_preparations(def, parsed, &planning.control())?;
        let handler_type =
            uqa_sql::routines::declaration::trigger_handler_type(def, &planning.control())?;
        let mut interpreter = Box::new(Self {
            planning,
            descriptions: None,
            preparations,
            services,
            def,
            datums,
            input_collation: parsed.input_collation,
            values: vec![Value::Null; datums.len()],
            case_operand: None,
            record_descriptors: HashMap::new(),
            bindings,
            cursor_arguments,
            err_stack: Vec::new(),
            error_context_attached: false,
            record_target: None,
            set_rows: Vec::new(),
            ret: Value::Null,
            ret_record_types: None,
            out_datums,
            found: parsed.found_datum,
            last_row_count: 0,
            is_set: def.returns_set() && handler_type.is_none(),
            returns_void: handler_type == Some(uqa_sql::ast::ExpressionPseudoType::EventTrigger)
                || parsed.scalar_result_oid
                    == Some(uqa_sql::catalog::type_metadata::pg_type_oid(
                        &ColumnType::Void,
                    )),
            variable_conflict: parsed.variable_conflict,
        });
        interpreter.bind_arguments(bound)?;
        // Each block initializes its own declared variables when reached.
        interpreter.set_found(false);
        Ok(interpreter)
    }

    fn bind_arguments(&mut self, bound: Vec<Value>) -> Result<(), SQLError> {
        // Bind call arguments onto the leading parameter datums.
        // Procedure OUT arguments start NULL (the placeholder value a
        // caller passes is discarded, matching PostgreSQL 14+).
        let mut bound = bound.into_iter();
        for (idx, param) in self.def.params.iter().enumerate() {
            let takes_argument = match param.mode {
                uqa_sql::ast::FunctionParamMode::In
                | uqa_sql::ast::FunctionParamMode::InOut
                | uqa_sql::ast::FunctionParamMode::Variadic => true,
                uqa_sql::ast::FunctionParamMode::Out => self.def.is_procedure,
                uqa_sql::ast::FunctionParamMode::Table => false,
            };
            let value = if takes_argument {
                let value = bound.next().ok_or_else(|| {
                    SQLError::Internal(format!(
                        "PL/pgSQL routine `{}` ran out of validated arguments while binding parameter {}",
                        self.def.name,
                        idx + 1
                    ))
                })?;
                if matches!(param.mode, uqa_sql::ast::FunctionParamMode::Out) {
                    Value::Null
                } else {
                    value
                }
            } else {
                Value::Null
            };
            if matches!(self.datums[idx], uqa_sql::plpgsql::PLpgSQLDatum::Rec { .. }) {
                self.assign_datum(idx, value)?;
            } else {
                self.values[idx] = value;
            }
        }
        if bound.next().is_some() {
            return Err(SQLError::Internal(format!(
                "PL/pgSQL routine `{}` left validated arguments unbound",
                self.def.name
            )));
        }
        Ok(())
    }

    pub fn into_outcome(self: Box<Self>) -> RoutineOutcome {
        let out_values = self
            .out_datums
            .iter()
            .map(|idx| self.values[*idx].clone())
            .collect();
        RoutineOutcome {
            value: self.ret,
            out_values,
            set_rows: self.set_rows,
            anonymous_record_column_types: self.ret_record_types,
            sql_result_kind: None,
        }
    }

    pub fn initialize_trigger_context(
        &mut self,
        parsed: &PLpgSQLFunction,
        context: &super::TriggerRoutineContext,
    ) -> Result<(), SQLError> {
        let descriptor =
            super::records::RecordVariableDescriptor::from_physical(context.row_descriptor.clone());
        for (datum, row) in [
            (parsed.new_datum, &context.new),
            (parsed.old_datum, &context.old),
        ] {
            if let Some(index) = datum {
                self.values[index] = match row {
                    Value::Record(fields) => Value::Record(
                        fields
                            .clone()
                            .with_type_oid(descriptor.type_oid())
                            .into_expanded_record(),
                    ),
                    value => value.clone(),
                };
                self.record_descriptors.insert(index, descriptor.clone());
            }
        }
        self.bind_trigger_promises(parsed, |promise| {
            Ok(match promise {
                PLpgSQLPromise::TriggerName => Value::Str(context.name.clone()),
                PLpgSQLPromise::Timing => Value::Str(context.when.clone()),
                PLpgSQLPromise::Level => {
                    Value::Str(if context.row { "ROW" } else { "STATEMENT" }.into())
                }
                PLpgSQLPromise::Operation => Value::Str(context.operation.clone()),
                PLpgSQLPromise::RelationOID => {
                    Value::Int(i64::from(context.row_descriptor.relation_oid))
                }
                PLpgSQLPromise::TableName => Value::Str(context.table_name.clone()),
                PLpgSQLPromise::TableSchema => Value::Str(context.table_schema.clone()),
                PLpgSQLPromise::ArgumentCount => {
                    Value::Int(i64::try_from(context.arguments.len()).map_err(|_| {
                        SQLError::Internal("trigger argument count exceeds i64".into())
                    })?)
                }
                PLpgSQLPromise::Arguments => {
                    let values = context
                        .arguments
                        .iter()
                        .cloned()
                        .map(Value::Str)
                        .collect::<Vec<_>>();
                    let arguments = if values.is_empty() {
                        uqa_core::ArrayValue::try_new(values)
                    } else {
                        uqa_core::ArrayValue::with_lower_bounds(values, vec![0])
                    };
                    Value::Array(arguments.ok_or_else(|| {
                        SQLError::Internal("invalid trigger argument array".into())
                    })?)
                }
                PLpgSQLPromise::Event | PLpgSQLPromise::CommandTag => {
                    return Err(SQLError::Internal(
                        "event trigger promise in a DML trigger".into(),
                    ));
                }
            })
        })
    }

    pub(super) fn initialize_event_trigger_context(
        &mut self,
        parsed: &PLpgSQLFunction,
        event: uqa_sql::catalog::events::DatabaseEvent,
        tag: uqa_sql::ast::CommandTag,
    ) -> Result<(), SQLError> {
        self.bind_trigger_promises(parsed, |promise| match promise {
            PLpgSQLPromise::Event => Ok(Value::Str(event.name().into())),
            PLpgSQLPromise::CommandTag => Ok(Value::Str(tag.name().into())),
            _ => Err(SQLError::Internal(
                "DML trigger promise in an event trigger".into(),
            )),
        })
    }

    fn bind_trigger_promises(
        &mut self,
        parsed: &PLpgSQLFunction,
        mut value: impl FnMut(PLpgSQLPromise) -> Result<Value, SQLError>,
    ) -> Result<(), SQLError> {
        for (index, datum) in parsed.datums.iter().enumerate() {
            if let PLpgSQLDatum::Var(variable) = datum {
                if let Some(promise) = variable.promise {
                    self.values[index] = value(promise)?;
                }
            }
        }
        Ok(())
    }

    pub fn run(&mut self, action: &PLpgSQLBlock) -> Result<(), SQLError> {
        let _context = self.enter_context();
        match self.exec_block(action)? {
            Flow::Return => Ok(()),
            Flow::Normal => self.complete_bare_return(),
            Flow::Exit(_) => Err(SQLError::Internal(
                "EXIT escaped every enclosing loop and block".into(),
            )),
            Flow::Continue(_) => Err(SQLError::Internal(
                "CONTINUE escaped every enclosing loop".into(),
            )),
        }
    }

    // -- expression / query plumbing -----------------------------------

    pub(super) fn resolver(&self) -> DatumResolver<'_> {
        DatumResolver {
            descriptions: self.descriptions,
            types: self.services.expressions,
            datums: self.datums,
            input_collation: self.input_collation,
            values: &self.values,
            case_operand: self.case_operand.as_ref(),
            record_descriptors: &self.record_descriptors,
            bindings: &self.bindings,
            param_count: self.def.params.len(),
        }
    }

    pub(super) fn eval_expr(&self, expr: &PLpgSQLExpression) -> Result<Value, SQLError> {
        self.eval_expr_with_type(expr).map(|(value, _)| value)
    }

    pub(super) fn eval_expr_with_type(
        &self,
        expr: &PLpgSQLExpression,
    ) -> Result<(Value, Option<ColumnType>), SQLError> {
        let prepared = self.prepare_expression(expr)?;
        self.eval_prepared_expression(&prepared)
    }

    pub(super) fn eval_prepared_expression(
        &self,
        prepared: &super::preparation::PreparedFragment,
    ) -> Result<(Value, Option<ColumnType>), SQLError> {
        self.execute_fragment(prepared)
            .and_then(|result| Self::expression_result(prepared, result))
    }

    /// Shape the result after nested calls have released their expression frames.
    fn expression_result(
        prepared: &super::preparation::PreparedFragment,
        result: SQLResult,
    ) -> Result<(Value, Option<ColumnType>), SQLError> {
        if result.rows.len() > 1 {
            return Err(SQLError::Routine {
                sqlstate: "21000".into(),
                message: "query returned more than one row".into(),
            });
        }
        if result.columns.len() != 1 {
            return Err(SQLError::Internal(
                "PL/pgSQL expression returned multiple columns".into(),
            ));
        }
        let value = result.value_at(0, 0).cloned().unwrap_or(Value::Null);
        // SPI materializes the result of a query. A simple expression can return the expanded input itself.
        let value = if prepared.simple_expression {
            value
        } else {
            let control = uqa_core::memory::ProductionControl::uncontrolled();
            uqa_sql::expr::composites::flatten_value_with_control(
                control.finish(value, None)?,
                &control,
            )?
            .into_uncontrolled()
            .expect("ordinary procedural query result")
        };
        Ok((value, result.column_types.first().cloned().flatten()))
    }

    pub(super) fn eval_boolean(&self, expr: &PLpgSQLExpression) -> Result<Option<bool>, SQLError> {
        let (value, declared_type) = self.eval_expr_with_type(expr)?;
        let source_type = declared_type.as_ref().map(coercion_type_name);
        match cast_value_from(&value, "boolean", source_type.as_deref())? {
            Value::Null => Ok(None),
            Value::Bool(value) => Ok(Some(value)),
            other => Err(SQLError::Internal(format!(
                "PL/pgSQL boolean coercion returned {other:?}"
            ))),
        }
    }

    pub(super) fn exec_query(&self, statement: &PLpgSQLStatement) -> Result<SQLResult, SQLError> {
        let prepared = self.prepare_statement(statement)?;
        self.execute_fragment(&prepared)
    }

    pub(super) fn set_found(&mut self, value: bool) {
        self.values[self.found] = Value::Bool(value);
    }

    pub(super) fn push_binding(&mut self, name: &str, idx: usize) {
        self.bindings.entry(name.to_string()).or_default().push(idx);
    }

    pub(super) fn pop_binding(&mut self, name: &str) {
        if let Some(stack) = self.bindings.get_mut(name) {
            stack.pop();
            if stack.is_empty() {
                self.bindings.remove(name);
            }
        }
    }
}
