//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve live composite field names by their retained physical attribute numbers.

use super::{invalid, list, Field, Node, Renderer, SQLError};

impl Renderer<'_> {
    pub(super) fn field_select(&self, node: &Node) -> Result<String, SQLError> {
        let field = super::types::SelectedField::read(node)?;
        let input = field.input;
        let number = field.number;
        let name = if field.anonymous_row() {
            let position = usize::try_from(number - 1).expect("positive field number");
            let args = list(input, "args")?;
            let names = list(input, "colnames")?;
            if args.len() != names.len() || position >= args.len() {
                return Err(invalid("invalid ROW field descriptor"));
            }
            let Field::StringValue(name) = &names[position] else {
                return Err(invalid("invalid ROW field name"));
            };
            name.clone()
        } else {
            let catalog = self
                .names
                .value_catalog()
                .ok_or_else(|| invalid("catalog type metadata is unavailable"))?;
            let ty = catalog.value_type_by_oid(field.input_type)?;
            let composite = super::types::composite_type(ty.as_ref())
                .ok_or_else(|| invalid("field selection input is not a composite type"))?;
            let descriptor = catalog
                .value_composite_type(composite.oid)?
                .ok_or_else(|| invalid("composite field descriptor is unavailable"))?;
            descriptor
                .attributes
                .iter()
                .find(|attribute| attribute.number == number)
                .ok_or_else(|| invalid("composite field attribute is unavailable"))?
                .name
                .clone()
        };
        let base = self.node(input, self.pretty)?;
        let base = if matches!(input.kind.as_str(), "FIELDSELECT" | "SUBSCRIPTINGREF") {
            base
        } else {
            format!("({base})")
        };
        Ok(format!("{base}.{}", crate::expr::quote_ident(&name)))
    }
}
