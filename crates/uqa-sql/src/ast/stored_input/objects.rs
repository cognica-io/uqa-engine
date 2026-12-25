//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Input, InputError, JSONToken};

impl<'a> Input<'a, '_> {
    pub fn object(
        &mut self,
        first: JSONToken<'a>,
        mut field: impl FnMut(&mut Self, &str, JSONToken<'a>) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        let mut cursor = self.object_cursor(first)?;
        while let Some((key, token)) = cursor.next(self)? {
            field(self, &key, token)?;
        }
        Ok(())
    }
}
