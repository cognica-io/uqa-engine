//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{RowPolicyAction, RowPolicyClauses, RowPolicyStmt};
use crate::catalog::dependencies::ObjectAddress;
use crate::catalog::row_security::{
    PolicyRange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity,
};
use uqa_core::memory::Produced;

stored_struct!(RowPolicyStmt {
    table: required,
    name: required,
    action: required
});
stored_struct!(RowPolicyClauses {
    roles: required,
    using: optional,
    with_check: optional
});
stored_enum!(RowPolicyAction {
    Create { command: optional, permissive: required, clauses: required },
    Alter(value), Rename(value), Drop { if_exists: required, cascade: required },
});

stored_enum!(PolicyRoles { Public, Roles(value) });
stored_struct!(PolicyRange {
    name: required,
    relation_oid: required,
    columns: required
});
stored_struct!(ObjectAddress {
    class_id: required,
    object_id: required,
    sub_id: required
});
stored_struct!(StoredPolicyPredicate {
    expression: required,
    catalog_node: required,
    owner: required,
    sources: required,
    dependencies: required
});
stored_struct!(StoredRowPolicy {
    oid: required,
    name: required,
    command: optional,
    permissive: required,
    roles: required,
    using: optional,
    with_check: optional
});
stored_struct!(TableRowSecurity fields(ROW_SECURITY_FIELDS) {
    enabled: required,
    forced: required,
    policies: required
});

impl TableRowSecurity {
    pub(in crate::ast) fn projected_policies(
        security: uqa_core::json::JsonValue<'_>,
    ) -> Result<uqa_core::json::JsonValue<'_>, uqa_core::json::JsonInputError> {
        crate::ast::stored_input::projected_field(security, ROW_SECURITY_FIELDS, "policies")?
            .ok_or(uqa_core::json::JsonInputError::Invalid)
    }
}

impl<'a> Input<'a, '_> {
    pub(in crate::ast) fn table_row_security(
        &mut self,
        token: JsonToken<'a>,
        values: &Values<'_>,
    ) -> Result<Produced<TableRowSecurity>, InputError> {
        self.stored(token, values).map(Into::into)
    }
}
