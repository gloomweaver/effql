import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Scope from "effect/Scope";
import * as SqlClient from "effect/sql/SqlClient";
import { afterAll, beforeAll, describe, expect, test } from "vite-plus/test";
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

  describe("with tables of the same names already in public", () => {
    // Regression: the migrations table in public (e.g. from local development)
    // made the Migrator skip migrations, and unqualified names leaked to public.
    // Only create (and later drop) what isn't there already, to leave a
    // developer's real tables alone.
    const created: Array<string> = [];
    const admin = TestDatabase.layerPg({ url, fallbackSearchPath: ["public"] });
    const onPublic = <A, E>(effect: Effect.Effect<A, E, SqlClient.SqlClient>) =>
      Effect.runPromise(
        Effect.gen(function* () {
          const sql = yield* SqlClient.SqlClient;
          yield* sql.unsafe("SET search_path TO public").unprepared;
          return yield* effect;
        }).pipe(Effect.provide(admin)),
      );
    const publicHas = (table: string) =>
      Effect.gen(function* () {
        const sql = yield* SqlClient.SqlClient;
        const rows =
          yield* sql`SELECT 1 FROM pg_tables WHERE schemaname = 'public' AND tablename = ${table}`;
        return rows.length > 0;
      });

    beforeAll(() =>
      onPublic(
        Effect.gen(function* () {
          const sql = yield* SqlClient.SqlClient;
          if (!(yield* publicHas("effect_sql_migrations"))) {
            yield* sql.unsafe(`
              CREATE TABLE public.effect_sql_migrations (
                migration_id integer PRIMARY KEY,
                created_at timestamptz NOT NULL DEFAULT now(),
                name text NOT NULL
              )`).unprepared;
            yield* sql.unsafe(
              `INSERT INTO public.effect_sql_migrations (migration_id, name) VALUES (1, 'users'), (2, 'posts')`,
            ).unprepared;
            created.push("effect_sql_migrations");
          }
          if (!(yield* publicHas("users"))) {
            // Deliberately incompatible with the test migrations: no primary key.
            yield* sql.unsafe("CREATE TABLE public.users (id integer)").unprepared;
            created.push("users");
          }
        }),
      ),
    );

    afterAll(() =>
      onPublic(
        Effect.gen(function* () {
          const sql = yield* SqlClient.SqlClient;
          for (const table of created) {
            yield* sql.unsafe(`DROP TABLE public."${table}" CASCADE`).unprepared;
          }
        }),
      ),
    );

    for (const fallbackSearchPath of [undefined, ["public"]]) {
      test(`still runs every migration in the test schema (fallbackSearchPath: ${JSON.stringify(fallbackSearchPath)})`, async () => {
        const result = await Effect.runPromise(
          Effect.gen(function* () {
            const sql = yield* SqlClient.SqlClient;
            yield* insertUser("a@example.com");
            const posts = yield* sql<{ readonly schema: string }>`
              SELECT schemaname AS schema FROM pg_tables
              WHERE tablename = 'posts' AND schemaname = current_schema()`;
            const applied = yield* sql<{ readonly n: number }>`
              SELECT count(*)::int AS n FROM ${sql(`${yield* currentSchema}.effect_sql_migrations`)}`;
            return { users: yield* countUsers, posts: posts.length, applied: applied[0]!.n };
          }).pipe(Effect.provide(TestDatabase.layerPg({ url, migrations, fallbackSearchPath }))),
        );
        expect(result).toEqual({ users: 1, posts: 1, applied: 2 });
      });
    }
  });
});
