//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The objects one catalog definition references, collected as `find_expr_references_walker` collects them into an `ObjectAddresses` list.

use uqa_sql::catalog::dependencies::{ObjectAddress, PROCEDURE_CLASS, RELATION_CLASS, TYPE_CLASS};

#[derive(Debug, Clone, Default)]
pub(super) struct References {
    addresses: Vec<ObjectAddress>,
}

impl References {
    pub(super) fn add(&mut self, address: ObjectAddress) {
        self.addresses.push(address);
    }

    pub(super) fn add_type(&mut self, oid: u32) {
        self.add(ObjectAddress::whole(TYPE_CLASS, oid));
    }

    pub(super) fn add_relation(&mut self, oid: u32) {
        self.add(ObjectAddress::whole(RELATION_CLASS, oid));
    }

    pub(super) fn add_column(&mut self, relation: u32, column_number: i32) {
        self.add(ObjectAddress::column(relation, column_number));
    }

    pub(super) fn add_routine(&mut self, oid: u32) {
        self.add(ObjectAddress::whole(PROCEDURE_CLASS, oid));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.addresses.is_empty()
    }

    /// `eliminate_duplicate_dependencies`: the references in `object_address_comparator` order without repeats. A whole relation that is referenced together with its columns gives way to the columns.
    pub(super) fn deduplicated(self) -> Vec<ObjectAddress> {
        ObjectAddress::distinct_references(self.addresses)
    }
}

#[cfg(test)]
mod tests;
