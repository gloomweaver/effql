import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Scope from "effect/Scope";
import * as SqlClient from "effect/sql/SqlClient";
import { describe, expect, test } from "vite-plus/test";
import { TestDatabase } from "../src/index.ts";
import { countUsers, insertUser, migrations } from "./fixtures.ts";

const url = process.env.EFFQL_TEST_DATABASE_URL;

const currentSchema = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const rows = yield* sql<{ readonly schema: string }>`SELECT current_schema() AS schema`;
  return rows[0]!.schema;
});

const schemaExists = (schema: string) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const rows = yield* sql`SELECT 1 FROM pg_namespace WHERE nspname = ${schema}`;
    return rows.length > 0;
  });

describe.skipIf(url === undefined)("TestDatabase.layerPg", () => {
  test("migrates an isolated schema and drops it afterwards", async () => {
    const schema = await Effect.runPromise(
      Effect.gen(function* () {
        const schema = yield* currentSchema;
        expect(schema).toMatch(/^effql_test_[0-9a-f]{12}$/);
        yield* insertUser("a@example.com");
        expect(yield* countUsers).toBe(1);
        return schema;
      }).pipe(Effect.provide(TestDatabase.layerPg({ url, migrations }))),
    );

    // Look from the outside, through a plain client on the same server.
    const exists = await Effect.runPromise(
      schemaExists(schema).pipe(Effect.provide(TestDatabase.layerPg({ url }))),
    );
    expect(exists).toBe(false);
  });

  test("parallel Layers do not see each other's rows", async () => {
    const counts = await Effect.runPromise(
      Effect.all(
        [1, 2, 3].map((n) =>
          Effect.gen(function* () {
            for (let i = 0; i < n; i++) yield* insertUser(`${n}-${i}@example.com`);
            return yield* countUsers;
          }).pipe(Effect.provide(TestDatabase.layerPg({ url, migrations }))),
        ),
        { concurrency: "unbounded" },
      ),
    );
    expect(counts).toEqual([1, 2, 3]);
  });

  test("keepSchema leaves the schema in place", async () => {
    const scope = Scope.makeUnsafe();
    const context = await Effect.runPromise(
      Layer.buildWithScope(TestDatabase.layerPg({ url, migrations, keepSchema: true }), scope),
    );
    const schema = await Effect.runPromise(currentSchema.pipe(Effect.provideContext(context)));
    await Effect.runPromise(Scope.close(scope, Exit.void));

    await Effect.runPromise(
      Effect.gen(function* () {
        expect(yield* schemaExists(schema)).toBe(true);
        const sql = yield* SqlClient.SqlClient;
        yield* sql.unsafe(`DROP SCHEMA "${schema}" CASCADE`).unprepared;
      }).pipe(Effect.provide(TestDatabase.layerPg({ url }))),
    );
  });

  test("fails with TestDatabaseError when no URL is configured", async () => {
    const previous = { a: process.env.EFFQL_TEST_DATABASE_URL, b: process.env.DATABASE_URL };
    delete process.env.EFFQL_TEST_DATABASE_URL;
    delete process.env.DATABASE_URL;
    try {
      const exit = await Effect.runPromiseExit(
        countUsers.pipe(Effect.provide(TestDatabase.layerPg({ migrations }))),
      );
      expect(Exit.isFailure(exit)).toBe(true);
      expect(String(exit)).toContain("TestDatabaseError");
    } finally {
      process.env.EFFQL_TEST_DATABASE_URL = previous.a;
      if (previous.b !== undefined) process.env.DATABASE_URL = previous.b;
    }
  });
});
