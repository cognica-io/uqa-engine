//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! AGE constructs label defaults directly from catalog addresses.

use super::{
    coercion::relabel_node, functions::CallNode, values, ColumnType, Field, Node, SQLError,
};
use crate::catalog::{
    builtin_routines::{AGEFunction, SequenceFunction},
    type_metadata::{pg_type_collation_oid, pg_type_oid},
};
use pg_query::protobuf::CoercionForm;
use uqa_core::Value;

fn call(oid: i64, result: ColumnType, input_collation: i64, arguments: Vec<Field>) -> Node {
    CallNode {
        oid,
        result,
        returns_set: false,
        variadic: false,
        format: CoercionForm::CoerceSqlSyntax,
        input_collation,
    }
    .encode(arguments)
    .node
}

/// The label lookup retains its original name constants. The regclass
/// argument follows the sequence OID through subsequent schema renames.
pub fn age_id_default(graph: &str, label: &str, sequence: i64) -> Result<Node, SQLError> {
    let name = |name: &str| values::constant(&Value::Str(name.into()), &ColumnType::Name);
    let lookup = AGEFunction::LabelID;
    let label = call(
        lookup.oid(),
        lookup.result_type(),
        pg_type_collation_oid(&ColumnType::Name),
        vec![name(graph)?.into(), name(label)?.into()],
    );
    let number = relabel_node(
        label.into(),
        pg_type_oid(&ColumnType::Integer),
        -1,
        0,
        CoercionForm::CoerceImplicitCast,
    );
    let sequence = values::constant(&Value::Int(sequence), &ColumnType::Regclass)?;
    let next = SequenceFunction::Next
        .signature(1)
        .expect("nextval signature");
    let entry = call(next.oid, ColumnType::BigInteger, 0, vec![sequence.into()]);
    let id = AGEFunction::GraphID;
    Ok(call(
        id.oid(),
        id.result_type(),
        0,
        vec![number.into(), entry.into()],
    ))
}

#[must_use]
pub fn age_properties_default() -> Node {
    let map = AGEFunction::EmptyMap;
    call(map.oid(), map.result_type(), 0, vec![])
}
