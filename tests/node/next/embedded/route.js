//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import { query } from "./database";

export const dynamic = "force-static";

export function GET() {
  const rows = query();
  if (rows.length !== 1 || rows[0].answer !== 42) throw new Error("Unexpected SQL result");
  return Response.json(rows);
}
