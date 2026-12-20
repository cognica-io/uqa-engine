//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import "server-only";
import { Engine } from "@cognica-io/uqa";

export function query() {
  const engine = new Engine();
  try {
    return engine.sqlSync("SELECT 42 AS answer").rows;
  } finally {
    engine.close();
  }
}
