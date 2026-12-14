//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publication names are durable tuple keys. Table and schema memberships belong to the same row.

crate::catalog::named_tuples::stored_rows!(
    publications,
    Publications,
    StoredPublication,
    PublicationCatalogInput,
    Publication,
    "uqa.publication.v1:"
);
