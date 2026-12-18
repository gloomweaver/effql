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
CREATE TABLE owners (
  id int8 PRIMARY KEY,
  email text NOT NULL UNIQUE,
  age int4 NOT NULL CHECK (age >= 0),
  prefs jsonb NOT NULL DEFAULT '{}'
);
CREATE TABLE pets (
  id int8 PRIMARY KEY,
  owner_id int8 NOT NULL REFERENCES owners (id)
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
    `queries = ["./sql/*.sql"]\nout_dir = "./generated"\nbrands = ["keys", "domains"]\nconstraint_errors = true\nlayout = "per-file"\n\n[db]\nurl = "${url}"\n\n[columns."owners.prefs"]\nts_type = "{ readonly theme: string }"\nschema = "Schema.Struct({ theme: Schema.String })"\n`,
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

test.skipIf(baseUrl === undefined)("maps constraint violations to typed errors", async () => {
  // oxlint-disable-next-line typescript/no-explicit-any -- the module is generated at test time
  const fail = (effect: Effect.Effect<unknown, any, SqlClient>): Promise<any> =>
    run(Effect.flip(effect));

  await run(generated.insertOwner({ id: 1n, email: "ada@example.com", age: 36 }));
  await run(generated.insertPet({ id: 1n, owner_id: 1n }));

  const duplicate = await fail(generated.insertOwner({ id: 2n, email: "ada@example.com", age: 1 }));
  expect(duplicate).toBeInstanceOf(generated.OwnersEmailKeyViolation);
  expect(duplicate).toMatchObject({
    _tag: "OwnersEmailKeyViolation",
    table: "owners",
    constraint: "owners_email_key",
  });
  expect(duplicate.detail).toContain("ada@example.com");

  const samePk = await fail(generated.insertOwner({ id: 1n, email: "b@example.com", age: 1 }));
  expect(samePk._tag).toBe("OwnersPkeyViolation");

  const negative = await fail(generated.insertOwner({ id: 3n, email: "c@example.com", age: -1 }));
  expect(negative._tag).toBe("OwnersAgeCheckViolation");

  const orphan = await fail(generated.insertPet({ id: 2n, owner_id: 99n }));
  expect(orphan).toMatchObject({ _tag: "PetsOwnerIdFkeyViolation", table: "pets" });

  // Deleting a referenced row reports the referencing table's foreign key.
  const referenced = await fail(generated.deleteOwner({ id: 1n }));
  expect(referenced._tag).toBe("PetsOwnerIdFkeyViolation");
});

test.skipIf(baseUrl === undefined)(
  "binds nullable and list parameters and counts rows",
  async () => {
    await run(generated.insertOwner({ id: 10n, email: "x@example.com", age: 50 }));
    await run(generated.insertOwner({ id: 11n, email: "y@example.com", age: 60 }));

    const both = await run(generated.findOwners({ ids: [10n, 11n, 12n], email: null }));
    expect(both).toEqual([
      { id: 10n, email: "x@example.com" },
      { id: 11n, email: "y@example.com" },
    ]);
    const one = await run(generated.findOwners({ ids: [10n, 11n], email: "y@example.com" }));
    expect(one).toEqual([{ id: 11n, email: "y@example.com" }]);

    expect(await run(generated.ownersOlderThan({ age: 55 }))).toEqual([{ id: 11n }]);
    const none = (await run(Effect.flip(generated.ownersOlderThan({ age: 1000 })))) as {
      _tag: string;
    };
    expect(none._tag).toBe("NoSuchElementError");

    const before = (await run(generated.birthday({ skip: [] }))) as number;
    const after = await run(generated.birthday({ skip: [10n] }));
    expect(after).toBe(before - 1);

    await run(generated.setPrefs({ id: 10n, prefs: { theme: "dark" } }));
    expect(await run(generated.getPrefs({ id: 10n }))).toEqual({ prefs: { theme: "dark" } });
  },
);
