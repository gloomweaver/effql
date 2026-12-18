#!/usr/bin/env node
// Starts an in-memory PGlite behind a Postgres wire-protocol socket for the
// effql binary, which builds the schema from migrations in it.
//
// Usage: pglite-server.mjs [extension...]
// Prints one JSON line to stdout once listening: {"port":1234,"version":"..."}
// and exits when stdin closes (the effql process owns the lifetime).
//
// @electric-sql/pglite and @electric-sql/pglite-socket are optional peer
// dependencies of @effql/cli: they are resolved from the current project
// first, then from next to this file.
import { createRequire } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const fromProject = createRequire(join(process.cwd(), "package.json"));
const fromHere = createRequire(import.meta.url);

function resolve(specifier) {
  for (const require of [fromProject, fromHere]) {
    try {
      return pathToFileURL(require.resolve(specifier)).href;
    } catch {
      // try the next location
    }
  }
  return undefined;
}

async function load(specifier) {
  const url = resolve(specifier);
  return url === undefined ? undefined : import(url);
}

function fail(message) {
  process.stderr.write(`${message}\n`);
  process.exit(1);
}

// Extension names as in CREATE EXTENSION; PGlite ships some in the main
// package (contrib) and others as @electric-sql/pglite-<name> packages.
const PACKAGE_NAMES = { vector: "pgvector" };

async function loadExtension(name) {
  const id = name.replaceAll("-", "_");
  const contrib = await load(`@electric-sql/pglite/contrib/${id}`);
  if (contrib?.[id]) return contrib[id];

  const pkg = `@electric-sql/pglite-${PACKAGE_NAMES[id] ?? id}`;
  const module = await load(pkg);
  if (module !== undefined) {
    const candidates = [
      module.default,
      module[id],
      module[PACKAGE_NAMES[id]],
      ...Object.values(module),
    ];
    const extension = candidates.find((value) => typeof value?.setup === "function");
    if (extension) return extension;
  }
  fail(
    `PGlite has no extension "${name}": it is not in @electric-sql/pglite/contrib and ${pkg} is not installed. ` +
      `Install ${pkg} if it exists, or build the schema in Postgres (set db.url or db.shadow_url and [shadow] engine = "postgres").`,
  );
}

const pglite = await load("@electric-sql/pglite");
const socket = await load("@electric-sql/pglite-socket");
if (pglite === undefined || socket === undefined) {
  fail(
    "The PGlite shadow database needs @electric-sql/pglite and @electric-sql/pglite-socket in your project: " +
      "npm install -D @electric-sql/pglite @electric-sql/pglite-socket",
  );
}

const extensions = {};
for (const name of process.argv.slice(2)) {
  extensions[name.replaceAll("-", "_")] = await loadExtension(name);
}

let db;
try {
  db = await pglite.PGlite.create({ extensions });
} catch (error) {
  fail(`Could not start PGlite: ${error instanceof Error ? error.message : String(error)}`);
}

const server = new socket.PGLiteSocketServer({ db, host: "127.0.0.1", port: 0 });
await server.start();
const port = Number(server.getServerConn().split(":").pop());
const { rows } = await db.query("SELECT current_setting('server_version') AS version");
process.stdout.write(`${JSON.stringify({ port, version: rows[0]?.version ?? "" })}\n`);

const shutdown = async () => {
  await server.stop().catch(() => {});
  await db.close().catch(() => {});
  process.exit(0);
};
process.stdin.on("end", shutdown);
process.stdin.on("close", shutdown);
process.stdin.resume();
process.on("SIGTERM", shutdown);
process.on("SIGINT", shutdown);
