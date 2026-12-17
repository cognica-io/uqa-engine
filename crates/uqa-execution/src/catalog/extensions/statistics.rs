//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Per-instance observations have separate physical tuples. Their OID is
//! inherited from the instance, in the statistics catalog's own address space.
crate::catalog::named_tuples::stored_rows!(
    extensions,
    ModelStatistics,
    StoredModelStatistics,
    ModelStatisticsInput,
    ModelStatistics,
    "uqa.model-statistics.v1:"
);
