//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{fields, variant, DefinitionImageReader, Frame, ImageFrame, Node, Part, SQLError};
use crate::catalog::row_security::{
    PolicyRange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity,
};
use uqa_core::{memory::MemoryBudget, CancellationToken};

/// Stream table policies with the stored-statement expression grammar, including correlated queries.
pub fn table_row_security_image_reader<'a>(
    security: &'a TableRowSecurity,
    memory: &'a MemoryBudget,
    cancellation: &'a CancellationToken,
) -> Result<DefinitionImageReader<'a>, SQLError> {
    let mut reader = DefinitionImageReader::start(
        ImageFrame::Plan(Frame::Node(security, 0)),
        crate::catalog::image::ROW_SECURITY,
        1,
        memory,
        cancellation,
    )?;
    reader.statement_expressions = true;
    Ok(reader)
}

image_struct!(TableRowSecurity {
    enabled,
    forced,
    policies
});
image_struct!(PolicyRange {
    name,
    relation_oid,
    columns
});
image_struct!(crate::catalog::dependencies::ObjectAddress {
    class_id,
    object_id,
    sub_id
});
image_struct!(StoredPolicyPredicate {
    expression,
    catalog_node,
    owner,
    sources,
    dependencies
});
image_struct!(StoredRowPolicy {
    oid,
    name,
    command,
    permissive,
    roles,
    using,
    with_check
});
image_enum!(PolicyRoles { 0 => Public, 1 => Roles(roles) });
