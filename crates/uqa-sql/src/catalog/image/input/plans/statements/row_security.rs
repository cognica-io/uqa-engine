//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Body, Empty, Field, Fields, Input, Kind, Node, PlanMemory, SQLError, Step};
use crate::catalog::dependencies::ObjectAddress;
use crate::catalog::row_security::{
    PolicyRange, PolicyRoles, StoredPolicyPredicate, StoredRowPolicy, TableRowSecurity,
};
use std::io::Read;
use uqa_core::{
    catalog_role::RoleIdentity,
    image_io::AsyncImageInput,
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

syntax_struct!(TableRowSecurity {
    enabled,
    forced,
    policies
});
syntax_struct!(PolicyRange {
    name,
    relation_oid,
    columns
});
syntax_struct!(ObjectAddress {
    class_id,
    object_id,
    sub_id
});
syntax_struct!(StoredPolicyPredicate {
    expression,
    catalog_node,
    owner,
    sources,
    dependencies
});
syntax_struct!(StoredRowPolicy {
    oid,
    name,
    command,
    permissive,
    roles,
    using,
    with_check
});
syntax_enum!(PolicyRoles, PolicyRoles::Public; 0 => Public, 1 => Roles(roles));
leaf!(Vec<RoleIdentity>, |input, memory, read| input_list!(
    read,
    input,
    memory,
    |input, _| { read!(input.identity()) }
));

type PolicyImage = (Budgeted<TableRowSecurity>, usize);

macro_rules! row_security_input {
    ($input:ident, $read:ident $(, $async:ident)?) => {
        impl $input<'_> {
            $($async)? fn table_row_security(&mut self) -> Result<PolicyImage, SQLError> {
                if $read!(self.header(crate::catalog::image::ROW_SECURITY))? != 1 {
                    return Err(invalid("table row security root count"));
                }
                let mut owner = $read!(self.native_tree::<Node>(Kind::RowSecurity))?;
                $read!(self.binary.end())?;
                let Node::RowSecurity(value) = std::mem::replace(&mut owner.tree.root, Node::Empty) else {
                    unreachable!("row security root")
                };
                let (payload, children) = owner.memory.into_parts();
                Ok((Budgeted::new(value, payload), children))
            }
        }
    };
}
row_security_input!(Input, read_field);
row_security_input!(Fields, await_field, async);

pub(crate) fn read_table_row_security_image(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<PolicyImage, SQLError> {
    Input::new(reader, memory, cancellation).table_row_security()
}

pub(crate) async fn read_table_row_security_image_from(
    binary: AsyncImageInput<'_>,
) -> Result<PolicyImage, SQLError> {
    Fields {
        binary,
        retained_children: &mut 0,
    }
    .table_row_security()
    .await
}
