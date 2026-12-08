//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! NUMA topology and placement of pages in native shared mappings.

#[cfg(target_os = "linux")]
#[allow(unsafe_code)] // Linux memory-policy and page-location queries.
mod linux;

#[derive(Debug, thiserror::Error)]
pub enum NUMAError {
    #[error("libnuma initialization failed or NUMA is not supported on this platform")]
    Unavailable,
    #[error("failed NUMA pages inquiry status: {}", inquiry_message(.0))]
    Inquiry(#[source] std::io::Error),
    #[error("invalid NUMA node id outside of allowed range [0, {maximum}]: {status}")]
    Node { maximum: u32, status: i32 },
    #[error(transparent)]
    Cancelled(#[from] uqa_core::QueryCancelled),
}

fn inquiry_message(error: &std::io::Error) -> String {
    #[cfg(target_os = "linux")]
    if let Some(message) = error.raw_os_error().and_then(linux::system_message) {
        return message;
    }
    error.to_string()
}

pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        linux::available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub struct NUMATopology {
    maximum: u32,
    page_size: usize,
}

impl NUMATopology {
    /// Bytes in one operating-system page.
    pub fn page_size(&self) -> usize {
        self.page_size
    }

    /// Number of node indices through the largest configured node.
    pub fn node_count(&self) -> usize {
        self.maximum as usize + 1
    }

    pub fn detect() -> Result<Self, NUMAError> {
        #[cfg(target_os = "linux")]
        {
            linux::topology()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(NUMAError::Unavailable)
        }
    }
}
