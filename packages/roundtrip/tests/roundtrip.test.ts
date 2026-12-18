// Generates a module with the effql binary against a real Postgres, then
// inserts and reads rows through it with @effect/sql-pg, so a type map that
// does not match what the driver returns fails here.
//
// Needs EFFQL_TEST_DATABASE_URL (a server where the test may create a
// database, with the ltree, hstore and citext contrib extensions) and a
// cargo build of the effql binary.
import { PgClient } from "@effect/sql-pg";
import * as Effect from "effect/Effect";
import * as Redacted from "effect/Redacted";
import { SqlClient } from "effect/sql/SqlClient";
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, expect, test } from "vite-plus/test";

const baseUrl = process.env.EFFQL_TEST_DATABASE_URL;
const project = fileURLToPath(new URL("./project", import.meta.url));
const launcher = fileURLToPath(new URL("../../cli/bin/effql.js", import.meta.url));

const SCHEMA = `
CREATE EXTENSION IF NOT EXISTS ltree;
CREATE EXTENSION IF NOT EXISTS hstore;
CREATE EXTENSION IF NOT EXISTS citext;
CREATE TYPE mood AS ENUM ('happy', 'sad');
CREATE TYPE address AS (street text, zip int4, tags text[]);
CREATE DOMAIN email AS citext;
CREATE TABLE things (
  id int8 PRIMARY KEY,
  small int2 NOT NULL,
  n int4 NOT NULL,
  big int8 NOT NULL,
  f float8 NOT NULL,
  num numeric NOT NULL,
  flag bool NOT NULL,
  label text NOT NULL,
  uid uuid NOT NULL,
  born date NOT NULL,
  at timestamptz NOT NULL,
  dur interval NOT NULL,
  data jsonb NOT NULL,
  raw bytea NOT NULL,
  ip inet NOT NULL,
  mood mood NOT NULL,
  moods mood[] NOT NULL,
  ints int4[] NOT NULL,
  path ltree NOT NULL,
  paths ltree[] NOT NULL,
  attrs hstore NOT NULL,
  email email NOT NULL,
  span int4range NOT NULL,
  cash money NOT NULL,
  pt point NOT NULL,
  home address NOT NULL
);
`;

const pg = (url: string) => PgClient.layer({ url: Redacted.make(url) });
const name = `effql_roundtrip_${randomUUID().replaceAll("-", "")}`;
let url = "";
// oxlint-disable-next-line typescript/no-explicit-any -- the module is generated at test time
let generated: any;

const admin = (statement: string, target = baseUrl!) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const sql = yield* SqlClient;
      yield* sql.unsafe(statement).unprepared;
    }).pipe(Effect.provide(pg(target))),
  );

const run = <A, E>(effect: Effect.Effect<A, E, SqlClient>) =>
  Effect.runPromise(effect.pipe(Effect.provide(pg(url))));

beforeAll(async () => {
  if (baseUrl === undefined) return;
  await admin(`CREATE DATABASE ${name}`);
  const target = new URL(baseUrl);
  target.pathname = `/${name}`;
  url = target.toString();
  // The driver has no simple-query protocol: run one statement at a time.
  for (const statement of SCHEMA.split(";")
    .map((s) => s.trim())
    .filter(Boolean)) {
    await admin(statement, url);
  }

  writeFileSync(
    `${project}/effql.toml`,
    `queries = ["./sql/*.sql"]\nout_dir = "./generated"\nbrands = ["keys", "domains"]\n\n[db]\nurl = "${url}"\n`,
  );
  const result = spawnSync(process.execPath, [launcher, "generate"], {
    cwd: project,
    encoding: "utf8",
  });
  if (result.status !== 0) {
    throw new Error(`effql generate failed:\n${result.stdout}\n${result.stderr}`);
  }
  generated = await import(`${project}/generated/index.ts`);
});

afterAll(async () => {
  if (baseUrl === undefined) return;
  await admin(`DROP DATABASE IF EXISTS ${name} WITH (FORCE)`);
});

const at = new Date("2026-01-02T03:04:05.678Z");
const uid = "0b6cc0c4-2f6b-4b5e-9a37-3e1f8d1d5a10";
const raw = new Uint8Array([0, 1, 2, 254, 255]);

test.skipIf(baseUrl === undefined)("round-trips every mapped type", async () => {
  await run(
    generated.insertThing({
      id: 1n,
      small: 7,
      n: 42,
      big: 12_345_678_901_234n,
      f: 1.5,
      num: "12.345",
      flag: true,
      label: "hello",
      uid,
      born: "2024-02-29",
      at,
      dur: { months: 1, days: 2, microseconds: 3_000_000n },
      data: { a: [1, "x", null], b: { c: true } },
      raw,
      ip: "10.0.0.1",
      mood: "happy",
      moods: ["happy", "sad"],
      ints: [1, 2, 3],
      path: "top.middle.leaf",
      paths: ["a.b", "c"],
      attrs: '"k"=>"v"',
      email: "Ada@Example.com",
      span: "[1,10)",
      cash: "12.50",
      pt: "(1,2)",
      home: '("Main St",12345,"{a,b}")',
    }),
  );

  const row = await run(generated.getThing({ id: 1n }));
  expect(row).toEqual({
    id: 1n,
    small: 7,
    n: 42,
    big: 12_345_678_901_234n,
    f: 1.5,
    num: "12.345",
    flag: true,
    label: "hello",
    uid,
    born: "2024-02-29",
    at,
    dur: { months: 1, days: 2, microseconds: 3_000_000n },
    data: { a: [1, "x", null], b: { c: true } },
    raw,
    ip: "10.0.0.1",
    mood: "happy",
    moods: ["happy", "sad"],
    ints: [1, 2, 3],
    path: "top.middle.leaf",
    paths: ["a.b", "c"],
    attrs: '"k"=>"v"',
    email: "Ada@Example.com",
    span: { lower: 1, upper: 10, lowerInclusive: true, upperInclusive: false, empty: false },
    cash: "$12.50",
    pt: "(1,2)",
    home: { street: "Main St", zip: 12345, tags: ["a", "b"] },
  });

  // Columns from the nullable side of a LEFT JOIN decode as null.
  const homes = await run(generated.listHomes({}));
  expect(homes).toEqual([
    { id: 1n, home: { street: "Main St", zip: 12345, tags: ["a", "b"] }, other_label: null },
  ]);
});
