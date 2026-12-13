//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{invalid, Input, InputError, JsonToken, Native, Parts, Stored, Values};
use crate::ast::{
    PublicationChange, PublicationMember, PublicationOptions, PublicationParameters,
    PublicationStmt, PublishedActions,
};

stored_struct!(PublishedActions { mask: required });
stored_struct!(PublicationOptions {
    actions: optional,
    via_root: optional,
    stored_generated: optional,
});
stored_enum!(PublicationParameters { Valid(value), Invalid(value) });
stored_enum!(PublicationChange { Add, Drop, Set });
stored_enum!(PublicationMember {
    Table { relation: required, only: required, columns: required, filter: optional, },
    Schema (value),
});
stored_enum!(PublicationStmt {
    Create { name: required, all_tables: required, members: required, options: required, },
    Options { name: required, options: required, },
    Members { name: required, action: required, members: required, },
    Rename { name: required, new_name: required, },
    Owner { name: required, owner: required, },
    Drop { names: required, if_exists: required, cascade: required, },
});

use crate::catalog::publications::{PublishedSchema, PublishedTable, StoredPublication};

stored_struct!(StoredPublication {
    oid: required,
    owner: required,
    all_tables: required,
    actions: required,
    via_root: required,
    stored_generated: required,
    tables: required,
    schemas: required,
});
stored_struct!(PublishedTable {
    oid: required,
    relation: required,
    columns: required,
    filter: required,
});
stored_struct!(PublishedSchema {
    oid: required,
    namespace: required,
});

impl<'a> Input<'a, '_> {
    pub(crate) fn publication_definition(
        &mut self,
        token: JsonToken<'a>,
        values: &Values<'_>,
    ) -> Result<uqa_core::memory::Produced<StoredPublication>, InputError> {
        self.stored::<StoredPublication>(token, values)
            .map(Into::into)
    }
}
