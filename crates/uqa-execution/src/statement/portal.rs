//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Session portal declaration and native row-streaming execution.

mod active;
pub use active::{ActivePortal, ActivePortalScope};
pub mod context;
pub mod declaration;
pub mod worker;

pub use context::{PortalQuery, SessionPortalCommandDeclaration, SessionPortalDeclaration};
mod registry;
pub use registry::{PortalRegistration, PortalRegistry};
