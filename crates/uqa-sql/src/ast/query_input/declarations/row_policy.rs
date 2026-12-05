//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::RowPolicyClauses;
use crate::catalog::dependencies::ObjectAddress;
use crate::catalog::row_security::{
    PolicyRange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity,
};

stored_struct!(RowPolicyClauses {
    roles: required,
    using: optional,
    with_check: optional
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
stored_struct!(TableRowSecurity {
    enabled: required,
    forced: required,
    policies: required
});
