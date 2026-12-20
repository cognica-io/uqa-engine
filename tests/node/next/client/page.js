//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

"use client";

import { query } from "./sql/database";

export default function Page() {
  return <button onClick={() => query()}>Run</button>;
}
