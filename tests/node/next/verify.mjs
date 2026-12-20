//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { once } from "node:events";
import { copyFile, mkdir, mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

const run = promisify(execFile);
const fixture = new URL("./", import.meta.url);
const root = await mkdtemp(join(tmpdir(), "uqa-next-"));
const env = { ...process.env, NEXT_TELEMETRY_DISABLED: "1" };

async function copy(cwd, source, destination = source) {
  await copyFile(new URL(source, fixture), join(cwd, destination));
}

async function install(name, optional) {
  const cwd = join(root, name);
  await mkdir(join(cwd, "app", "sql"), { recursive: true });
  await copy(cwd, "package.json");
  await copy(cwd, "package-lock.json");
  await run("npm", ["ci", "--ignore-scripts", "--no-audit", "--no-fund",
    optional ? "--include=optional" : "--omit=optional"], { cwd, env });
  const scope = join(cwd, "node_modules", "@cognica-io");
  const installed = await readdir(scope);
  const manifest = JSON.parse(await readFile(join(scope, "uqa", "package.json"), "utf8"));
  const native = installed.filter(item => Object.hasOwn(manifest.optionalDependencies, "@cognica-io/" + item));
  assert.equal(native.length, optional ? 1 : 0, JSON.stringify(installed));
  console.log(name, manifest.version, installed);
  await copy(cwd, name + "/route.js", "app/sql/route.js");
  return cwd;
}

async function build(cwd, settings = {}) {
  try {
    const { stdout } = await run(process.execPath, ["node_modules/.bin/next", "build"], {
      cwd, env: { ...env, ...settings },
    });
    console.log(stdout);
  } catch (error) {
    error.message += "\n" + error.stdout;
    throw error;
  }
}

async function verifyHTTP() {
  const cwd = await install("http", false);
  let requests = 0;
  const server = createServer(async (request, response) => {
    const parts = [];
    for await (const data of request) parts.push(data);
    const body = JSON.parse(Buffer.concat(parts).toString("utf8"));
    assert.equal(request.url, "/v1/sql");
    assert.equal(request.headers.authorization, "Bearer fixture-token");
    assert.equal(body.sql, "SELECT 42 AS answer");
    requests++;
    response.writeHead(200, { "content-type": "application/json", "x-request-id": "fixture" });
    response.end(JSON.stringify({
      columns: ["answer"], rows: [{ answer: 42 }], affected_rows: 0, request_id: "fixture",
    }));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    await build(cwd, { TEST_SQL_ORIGIN: "http://127.0.0.1:" + server.address().port });
    assert.ok(requests > 0, "The prerendered route must submit SQL");
  } finally {
    server.close();
  }
}

async function verifyEmbedded() {
  const cwd = await install("embedded", true);
  await copy(cwd, "embedded/next.config.mjs", "next.config.mjs");
  await copy(cwd, "embedded/database.js", "app/sql/database.js");
  await build(cwd);
  await copy(cwd, "client/page.js", "app/page.js");
  await copy(cwd, "client/layout.js", "app/layout.js");
  await assert.rejects(build(cwd), error => {
    assert.match(error.message, /server-only/i);
    assert.match(error.message, /client component/i);
    assert.match(error.message, /database\.js/);
    return true;
  });
  console.log("The client build rejected the server-only database module.");
}

try {
  await verifyHTTP();
  await verifyEmbedded();
} finally {
  await rm(root, { recursive: true, force: true });
}
