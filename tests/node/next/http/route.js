//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import { HttpEngine } from "@cognica-io/uqa/http";

export const dynamic = "force-static";

export async function GET() {
  const engine = new HttpEngine(process.env.TEST_SQL_ORIGIN, "fixture-token");
  const { rows } = await engine.sql("SELECT 42 AS answer");
  if (rows.length !== 1 || rows[0].answer !== 42) throw new Error("Unexpected SQL response");
  return Response.json(rows);
}
