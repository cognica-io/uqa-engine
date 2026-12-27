//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::schema::{RecordDescriptor, RecordFieldMetadata, RecordFields, RecordMetadata};
use crate::{ColumnType, SQLError};
use uqa_core::memory::{ProductionControl, ProductionVec};

#[derive(Clone, Copy)]
pub struct FixedRecordOutput {
    pub names: &'static [&'static str],
    pub types: &'static [ColumnType],
}

impl FixedRecordOutput {
    pub fn metadata(self, control: &ProductionControl<'_>) -> Result<RecordMetadata, SQLError> {
        let types = RecordFields::from_types_with_control(self.types.iter().map(Some), control)?;
        let mut names = ProductionVec::new(*control);
        let mut fields = ProductionVec::new(*control);
        for (&name, ty) in self.names.iter().zip(self.types) {
            names.push_produced(control.copy_text(name)?)?;
            fields.push_copy(RecordFieldMetadata {
                collation_oid: u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(
                    ty,
                ))
                .expect("field collation identity"),
                sql_unknown: false,
            })?;
        }
        let descriptor = RecordDescriptor::from_parts_with_control(
            types.clone(),
            Some(names.finish()?),
            fields.finish()?,
            control,
        )?;
        Ok(RecordMetadata {
            types: Some(types),
            descriptor: Some(descriptor),
        })
    }
}
