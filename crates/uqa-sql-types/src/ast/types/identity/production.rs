//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bound identity rendering borrows its leaf and admits one destination for every array dimension.

use super::{ColumnType, UserTypeIdentity};
use uqa_core::{
    memory::{Produced, ProductionControl},
    ValueRetentionError,
};

impl ColumnType {
    pub fn user_type_identity_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<String>>, ValueRetentionError> {
        control.check()?;
        let mut leaf = self;
        let mut dimensions = 0;
        while let ColumnType::Array(element) = leaf {
            control.check()?;
            leaf = element;
            dimensions += 1;
        }
        let Some(mut identity) = UserTypeIdentity::scalar(leaf) else {
            return Ok(None);
        };
        identity.dimensions = dimensions;
        identity.render_with_control(control).map(Some)
    }
}
