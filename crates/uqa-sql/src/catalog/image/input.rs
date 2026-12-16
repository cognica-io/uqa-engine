//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admitted field decoding leaves native publication to the owning catalog.

use super::{fields::Privileges, invalid};
use crate::{ast::ObjectACLEntry, catalog::roles::RoleIdentity, SQLError};
use std::{cmp::Ordering, io::Read};
use uqa_core::{
    catalog_role::BoundACLEntry,
    image_io::{decode_image, AsyncImageInput, ImageInput},
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

#[macro_use]
mod grammar;

mod authorities;
mod callbacks;
mod collation_definitions;
mod collections;
mod column_types;
mod continuation;
mod domains;
mod event_triggers;
mod expressions;
mod extensions;
mod fields;
mod fixed_records;
mod foreign_servers;
mod foreign_wrappers;
mod functions;
mod graph_oids;
mod large_objects;
mod memberships;
mod metadata;
mod parameters;
mod plans;
mod publications;
mod replication_origins;
mod role_settings;
mod roles;
mod scalars;
mod security;
mod security_labels;
mod sequences;
mod statistics;
mod structured_types;
mod subscriptions;
mod table_security;
mod tables;
mod text_search_definitions;
mod triggers;
mod types;
mod user_mappings;
mod views;
#[cfg(test)]
pub(super) mod window_tests;
pub(super) use authorities::{builtin_routines, system_relations};
mod default_acl;
pub(super) use collation_definitions::collation_definitions;
pub use continuation::CatalogImageInput;
pub(super) use default_acl::default_acls;
pub(super) use domains::domains;
pub(super) use event_triggers::event_triggers;
pub(super) use expressions::expression_image;
pub(super) use fixed_records::{casts, index_support, operators, transforms};
pub(super) use foreign_servers::foreign_servers;
pub(super) use foreign_wrappers::foreign_wrappers;
pub(super) use functions::function_binding_image;
pub(super) use graph_oids::graph_oids;
pub(super) use large_objects::large_objects;
pub(super) use memberships::memberships;
pub(super) use parameters::parameter_grants;
pub(crate) use plans::StoredSyntaxRetirement;
pub(super) use plans::{read_routines as routines, read_rules as rules};
pub(crate) use plans::{read_table_row_security_image, read_table_row_security_image_from};
pub use plans::{CapturedExpressionPlan, CapturedPlan, CapturedQuery, CapturedStatement};
pub(super) use role_settings::role_settings;
pub(super) use roles::roles;
pub(super) use scalars::scalar_image;
pub use scalars::CapturedScalar;
pub(super) use security::{database, schemas};
pub(super) use security_labels::security_labels;
pub(super) use sequences::sequence_authorities;
pub(super) use structured_types::{composites, ranges};
pub(super) use table_security::{bound_table_security, bound_table_security_from, table_security};
pub use tables::{
    read_columns_image, read_columns_image_from, read_columns_image_with_footprint,
    read_dropped_attributes_image, read_dropped_attributes_image_from, read_foreign_keys_image,
    read_foreign_keys_image_from, read_table_checks_image, read_table_checks_image_from,
    read_table_checks_image_with_footprint, read_table_hierarchy_image,
    read_table_hierarchy_image_from, read_table_hierarchy_image_with_footprint,
    read_table_keys_image, read_table_keys_image_from,
};
pub(super) use text_search_definitions::text_search_definitions;
pub(super) use triggers::triggers;
pub(super) use types::{enums, shells};
pub(super) use user_mappings::user_mappings;
pub(super) use views::views;

struct Fields<'a> {
    binary: AsyncImageInput<'a>,
    retained_children: &'a mut usize,
}

struct Input<'a> {
    binary: ImageInput<'a>,
    retained_children: usize,
}
impl<'a> Input<'a> {
    fn new(
        reader: &'a mut dyn Read,
        memory: &'a MemoryBudget,
        cancellation: &'a CancellationToken,
    ) -> Self {
        Self {
            retained_children: 0,
            binary: ImageInput {
                reader,
                memory,
                cancellation,
            },
        }
    }
    fn fields<T, F>(&mut self, read: F) -> Result<T, SQLError>
    where
        F: for<'b> AsyncFnOnce(Fields<'b>) -> Result<T, SQLError>,
    {
        let retained_children = &mut self.retained_children;
        decode_image(
            self.binary.reader,
            self.binary.memory,
            self.binary.cancellation,
            async |binary| {
                read(Fields {
                    binary,
                    retained_children,
                })
                .await
            },
        )
    }
    fn checkpoint(&self) -> Result<(), SQLError> {
        self.binary.cancellation.check()?;
        Ok(())
    }
    fn header(&mut self, magic: [u8; 8]) -> Result<usize, SQLError> {
        self.fields(async |mut input| input.header(magic).await)
    }
    fn flag(&mut self) -> Result<bool, SQLError> {
        self.fields(async |mut input| input.flag().await)
    }
    fn tuple_location(&mut self) -> Result<uqa_core::TupleLocation, SQLError> {
        self.fields(async |mut input| input.tuple_location().await)
    }
    fn optional_tuple_location(&mut self) -> Result<Option<uqa_core::TupleLocation>, SQLError> {
        self.fields(async |mut input| input.optional_tuple_location().await)
    }
    fn oid(&mut self) -> Result<i64, SQLError> {
        self.fields(async |mut input| input.oid().await)
    }
    fn identity(&mut self) -> Result<RoleIdentity, SQLError> {
        self.fields(async |mut input| input.identity().await)
    }
    fn compare_text(&self, left: &str, right: &str) -> Result<Ordering, SQLError> {
        let mut comparison = fields::TextComparison::new(left, right);
        loop {
            self.binary.cancellation.check()?;
            if let Some(order) = comparison.advance() {
                return Ok(order);
            }
        }
    }
    fn ordered_name(&mut self, previous: Option<&String>) -> Result<Budgeted<String>, SQLError> {
        self.fields(async |mut input| input.ordered_name(previous).await)
    }
    fn acl<P: Privileges>(&mut self) -> Result<Budgeted<Option<Vec<BoundACLEntry<P>>>>, SQLError> {
        self.fields(async |mut input| input.acl::<P>().await)
    }
    fn acl_entries<P: Privileges>(&mut self) -> Result<Budgeted<Vec<BoundACLEntry<P>>>, SQLError> {
        self.fields(async |mut input| input.acl_entries::<P>().await)
    }
    fn object_acl(&mut self) -> Result<Budgeted<Vec<ObjectACLEntry>>, SQLError> {
        self.fields(async |mut input| input.object_acl().await)
    }
}

fn validate_identity(identity: RoleIdentity) -> Result<(), SQLError> {
    if !identity.is_valid()
        || ((identity.oid == RoleIdentity::BOOTSTRAP.oid)
            != (identity.object_id == RoleIdentity::BOOTSTRAP.object_id))
    {
        return Err(invalid("role identity"));
    }
    Ok(())
}

impl Fields<'_> {
    async fn checkpoint(&mut self) -> Result<(), SQLError> {
        Ok(self.binary.checkpoint().await?)
    }
}
