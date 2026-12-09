//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog publication, guards, and durable Engine state.

mod active_io;
mod alteration_authority;
mod analyzers;
mod domains;
mod events;
mod foreign_tables;
mod hierarchy_restoration;
mod index_drop_binding;
mod index_identities;
mod index_registry;
mod path_indexes;
mod ranges;
mod relation_attributes;
mod relations;
mod roles;
mod routines;
mod row_type_arrays;
mod schema_publication;
mod schemas;
mod sequences;
mod set_returning_definitions;
mod set_returning_placements;
mod table_alteration;
mod table_alteration_locks;
mod table_authorization;
mod table_grants;
mod table_ownership;

mod table_removal;
