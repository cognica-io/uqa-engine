//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Host registrations for database startup and restoration.

pub use uqa_core::extensions::{
    EnvelopeError, ExtensionFrame, ExtensionTypeIdentity, ExtensionValue, StorageIdentity,
    StorageLayout,
};
pub use uqa_execution::catalog::extensions::runtime::{
    bridge, ArtifactIdentity, ByteOutput, Deployment, ExtensionRegistry, ExtensionRegistryBuilder,
    OutputError, TextOutput, TypeCodec, TypeContext, TypeError, TypeImplementation, TypeRequest,
    TypeResult, TypeRuntime,
};
pub mod models {
    pub use uqa_execution::catalog::extensions::runtime::models::*;
    pub use uqa_sql::catalog::extensions::models::*;
    pub use uqa_storage::model_records::decode_counter;
}
pub use uqa_sql::catalog::extensions::*;
