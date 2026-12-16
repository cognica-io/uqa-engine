//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep extension rows in the shared named catalog tuple transaction.

crate::catalog::named_tuples::stored_rows!(
    extensions,
    InstalledExtensions,
    StoredExtension,
    ExtensionCatalogInput,
    Extension,
    "uqa.extension.v1:"
);
