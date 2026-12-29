//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Input, InputError, JSONToken, Produced, Values};
use crate::ast::{
    stored_input::{boolean, unit},
    TableConstraintSet,
};

mod fields;
use fields::retain;
pub(crate) use fields::ParsedTableConstraints;

const CONSTRAINT_FIELDS: &[&str] = &[
    "dropped_attributes",
    "columns_declared",
    "checks",
    "foreign_keys",
    "key_constraints",
    "persistence",
    "on_commit",
    "hierarchy",
    "catalog_oids",
    "row_type_array_name",
    "row_security",
    "storage_options",
];

impl TableConstraintSet {
    /// Locate the stored declarations that can call application functions, without decoding unrelated fields or retaining every predicate at once.
    pub fn projected_checks_and_policies(
        value: uqa_core::json::JsonValue<'_>,
    ) -> Result<
        (
            Option<uqa_core::json::JsonValue<'_>>,
            Option<uqa_core::json::JsonValue<'_>>,
        ),
        uqa_core::json::JsonInputError,
    > {
        use crate::ast::stored_input::projected_field;
        let checks = projected_field(value, CONSTRAINT_FIELDS, "checks")?;
        let policies = projected_field(value, CONSTRAINT_FIELDS, "row_security")?
            .map(crate::catalog::row_security::TableRowSecurity::projected_policies)
            .transpose()?;
        Ok((checks, policies))
    }
}

impl<'a> Input<'a, '_> {
    pub(super) fn table_constraints(
        &mut self,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<Produced<TableConstraintSet>, InputError> {
        self.table_constraint_fields(token, values)?
            .into_produced(&self.control)
    }

    pub(super) fn table_constraint_fields(
        &mut self,
        token: JSONToken<'a>,
        values: &Values<'_>,
    ) -> Result<ParsedTableConstraints, InputError> {
        let mut result = ParsedTableConstraints::new(&self.control)?;
        let constraints = &mut result.value;
        let memory = &mut result.memory;
        self.fields_with_defaults(token, CONSTRAINT_FIELDS, 0, 0, |input, index, token| {
            match index {
                0 => {
                    constraints.dropped_attributes = retain(
                        &mut memory.dropped_attributes,
                        input.array(token, Self::dropped_column)?,
                    );
                }
                1 if token == JSONToken::Null => (),
                1 => constraints.columns_declared = Some(boolean(token)?),
                2 => {
                    constraints.checks = retain(
                        &mut memory.checks,
                        input.array(token, |input, token| input.table_check(token, values))?,
                    );
                }
                3 => {
                    constraints.foreign_keys = retain(
                        &mut memory.foreign_keys,
                        input.array(token, Self::table_foreign_key)?,
                    );
                }
                4 => {
                    constraints.key_constraints = retain(
                        &mut memory.key_constraints,
                        input.array(token, Self::table_key)?,
                    );
                }
                5 => constraints.persistence = unit(&input.unit_tag(token)?)?,
                6 => constraints.on_commit = unit(&input.unit_tag(token)?)?,
                7 => {
                    constraints.hierarchy =
                        retain(&mut memory.hierarchy, input.table_hierarchy(token, values)?);
                }
                8 if token == JSONToken::Null => (),
                8 => constraints.catalog_oids = Some(input.relation_oids(token)?),
                9 => {
                    constraints.row_type_array_name =
                        retain(&mut memory.row_type_array_name, input.optional_text(token)?);
                }
                11 => {
                    let options = retain(&mut memory.storage_options, input.texts(token)?);
                    constraints.storage_options =
                        crate::schema::relation_options::TableOptions::try_from(options)
                            .map_err(|_| crate::ast::stored_input::invalid())?;
                }
                _ => {
                    constraints.row_security = retain(
                        &mut memory.row_security,
                        input.table_row_security(token, values)?,
                    );
                }
            }
            Ok(())
        })?;
        self.control.check()?;
        Ok(result)
    }
}
