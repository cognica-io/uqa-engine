//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{ColumnType, InputError, JSONToken, Produced};
use crate::ast::stored_input::{number, unit, Input};
use crate::ast::{CompositeTypeReference, EnumTypeReference, RangeAlignment, RangeTypeReference};

impl<'a> Input<'a, '_> {
    pub(super) fn reference(
        &mut self,
        tag: &str,
        token: JSONToken<'a>,
    ) -> Result<Produced<ColumnType>, InputError> {
        let names: &[&str] = match tag {
            "Base" => &["schema", "name", "oid", "object_id", "metadata"],
            "Shell" => &["schema", "name", "oid", "object_id"],
            "Enum" => &["schema", "name", "oid", "array_oid"],
            "Composite" => &["schema", "name", "oid", "array_oid", "relation_oid"],
            _ => &["schema", "name", "oid", "array_oid", "alignment"],
        };
        let (mut schema, mut name) = (None, None);
        let (mut oid, mut array_oid, mut relation_oid) = (0, 0, 0);
        let mut object_id = None;
        let mut metadata = None;
        let mut alignment = RangeAlignment::Integer;
        self.fields(
            token,
            names,
            (1 << names.len()) - 1,
            |input, index, token| {
                match index {
                    0 => schema = Some(input.text(token)?),
                    1 => name = Some(input.text(token)?),
                    2 => oid = number(token)?,
                    3 if matches!(tag, "Shell" | "Base") => {
                        object_id = Some(input.identity(token)?);
                    }
                    3 => array_oid = number(token)?,
                    4 if tag == "Base" => metadata = Some(input.stored_type_metadata(token)?),
                    4 if tag == "Composite" => relation_oid = number(token)?,
                    4 => alignment = unit(&input.unit_tag(token)?)?,
                    _ => unreachable!("declared reference field"),
                }
                Ok(())
            },
        )?;
        if let Some(metadata) = metadata {
            return Ok(ColumnType::base_with_control(
                schema.expect("schema"),
                name.expect("name"),
                oid,
                object_id.expect("object id"),
                metadata,
                &self.control,
            )?);
        }
        let (schema, schema_memory) = schema.expect("required schema").into_parts();
        let (name, name_memory) = name.expect("required name").into_parts();
        let value = match tag {
            "Shell" => ColumnType::Shell(super::super::ShellTypeReference {
                schema,
                name,
                oid,
                object_id: object_id.expect("required object identity"),
            }),
            "Enum" => ColumnType::Enum(EnumTypeReference {
                schema,
                name,
                oid,
                array_oid,
            }),
            "Composite" => ColumnType::Composite(CompositeTypeReference {
                schema,
                name,
                oid,
                array_oid,
                relation_oid,
            }),
            _ => {
                let reference = RangeTypeReference {
                    schema,
                    name,
                    oid,
                    array_oid,
                    alignment,
                };
                if tag == "DeclaredRange" {
                    ColumnType::DeclaredRange(reference)
                } else {
                    ColumnType::DeclaredMultirange(reference)
                }
            }
        };
        Ok(self
            .control
            .finish(value, self.control.combine(schema_memory, name_memory))?)
    }
}
