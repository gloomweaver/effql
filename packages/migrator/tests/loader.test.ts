import { NodeServices } from "@effect/platform-node";
import * as Effect from "effect/Effect";
import { fileURLToPath } from "node:url";
import { expect, test } from "vite-plus/test";
import {
  fromSqlFileSystem,
  fromSqlRecord,
  parseMigrationFileName,
  readSqlMigrations,
  sqlMigrationsFromRecord,
} from "../src/index.ts";

const fixtures = fileURLToPath(new URL("./fixtures/migrations", import.meta.url));

const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices>) =>
  Effect.runPromise(Effect.provide(effect, NodeServices.layer));

test("parses <id>_<name>.sql file names", () => {
  expect(parseMigrationFileName("0001_init.sql")).toEqual({ id: 1, name: "init" });
  expect(parseMigrationFileName("migrations/0042_add_posts.sql")).toEqual({
    id: 42,
    name: "add_posts",
  });
  expect(parseMigrationFileName("C:\\db\\7_seed-data.sql")).toEqual({ id: 7, name: "seed-data" });
  expect(parseMigrationFileName("0001_init.down.sql")).toBeUndefined();
  expect(parseMigrationFileName("init.sql")).toBeUndefined();
  expect(parseMigrationFileName("0001_init.ts")).toBeUndefined();
  expect(parseMigrationFileName("README.md")).toBeUndefined();
});

test("readSqlMigrations returns sorted SQL sources and skips other files", async () => {
  const sources = await run(readSqlMigrations(fixtures));
  expect(sources.map(({ id, name, fileName }) => [id, name, fileName])).toEqual([
    [1, "init", "0001_init.sql"],
    [2, "add_posts", "0002_add_posts.sql"],
    [10, "seed", "0010_seed.sql"],
  ]);
  expect(sources[1]!.sql).toContain("CREATE TABLE posts");
});

test("fromSqlFileSystem resolves migrations sorted by numeric id", async () => {
  const resolved = await run(fromSqlFileSystem(fixtures));
  expect(resolved.map(([id, name]) => [id, name])).toEqual([
    [1, "init"],
    [2, "add_posts"],
    [10, "seed"],
  ]);
  // The load step reads the file and yields an Effect, as the migrator expects.
  const migration = await Effect.runPromise(resolved[0]![2] as Effect.Effect<unknown>);
  expect(Effect.isEffect(migration)).toBe(true);
});

test("fromSqlFileSystem fails with a MigrationError for a missing directory", async () => {
  const error = await run(Effect.flip(fromSqlFileSystem(`${fixtures}/does-not-exist`)));
  expect(error._tag).toBe("MigrationError");
  expect(error.kind).toBe("Failed");
});

test("fromSqlRecord accepts bundler-style records", async () => {
  const resolved = await Effect.runPromise(
    fromSqlRecord({
      "./migrations/0002_b.sql": "select 2",
      "./migrations/0001_a.sql": "select 1",
      "./migrations/notes.txt": "ignored",
    }),
  );
  expect(resolved.map(([id, name]) => [id, name])).toEqual([
    [1, "a"],
    [2, "b"],
  ]);
});

test("duplicate ids fail with kind Duplicates and name both files", async () => {
  const error = await Effect.runPromise(
    Effect.flip(fromSqlRecord({ "1_a.sql": "select 1", "001_b.sql": "select 2" })),
  );
  expect(error.kind).toBe("Duplicates");
  expect(error.message).toContain("1_a.sql");
  expect(error.message).toContain("001_b.sql");
});

test("sqlMigrationsFromRecord keeps the SQL text", () => {
  expect(sqlMigrationsFromRecord({ "3_x.sql": "select 3" })).toEqual([
    { id: 3, name: "x", fileName: "3_x.sql", sql: "select 3" },
  ]);
});
