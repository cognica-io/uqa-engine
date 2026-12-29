//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` defaults shared by the settings catalog and statistics maintenance.

pub const AUTOMATIC_ANALYZE_ENABLED: bool = true;
pub const ANALYZE_THRESHOLD: i32 = 50;
pub const ANALYZE_SCALE_FACTOR: f64 = 0.1;
pub const MAX_ANALYZE_SCALE_FACTOR: f64 = 100.0;
