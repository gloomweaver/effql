# @effql/testing

Zero-boilerplate test databases for Effect 4 SQL. One Layer boots an isolated database, runs your migrations and hands your tests a clean `SqlClient`, so generated effql queries (or any `effect/sql` code) run against real Postgres with no setup code.

```bash
npm install -D @effql/testing @effect/sql-pglite   # in-memory PGlite, no server needed
npm install -D @effql/testing @effect/sql-pg       # a real Postgres server
```

## Usage

```ts
import { TestDatabase } from "@effql/testing";
import { fromSqlFileSystem } from "@effql/migrator";
import { NodeServices } from "@effect/platform-node";
import { Effect, Layer } from "effect";
import { expect, test } from "vite-plus/test"; // or "vitest"
import { createUser, getUser } from "../generated/index.ts";

const TestDb = TestDatabase.layerPglite({
  migrations: fromSqlFileSystem("./migrations"),
}).pipe(Layer.provide(NodeServices.layer));

test("creates a user", () =>
  Effect.gen(function* () {
    yield* createUser({ id: "11111111-1111-1111-1111-111111111111", email: "a@example.com" });
    const user = yield* getUser({ id: "11111111-1111-1111-1111-111111111111" });
    expect(user.email).toBe("a@example.com");
  }).pipe(Effect.provide(TestDb), Effect.runPromise));
```

Every `Effect.provide(TestDb)` builds the Layer again, so each test gets an empty, freshly migrated database. To share one database across a file, build the Layer once and call `TestDatabase.truncateAll()` between tests.

## Layers

### `TestDatabase.layerPglite(options)`

An in-memory [PGlite](https://pglite.dev) database (Postgres compiled to WASM). Provides `PgliteClient` and `SqlClient`. Needs `@effect/sql-pglite`. Pass PGlite settings such as `extensions` through `client`.

### `TestDatabase.layerPg(options)`

Creates a schema with a random name (`effql_test_<hex>`) on a real Postgres server, sets the client's `search_path` to it alone, runs the migrations and provides `PgClient` and `SqlClient`. The schema is dropped with `CASCADE` when the Layer closes. Parallel tests can share one server. Needs `@effect/sql-pg`.

| Option               | Default                                         |
| -------------------- | ----------------------------------------------- |
| `url`                | `EFFQL_TEST_DATABASE_URL`, then `DATABASE_URL`  |
| `schemaPrefix`       | `effql_test`                                    |
| `fallbackSearchPath` | `[]` (e.g. `["public"]` for extensions there)   |
| `keepSchema`         | `false` (set `true` to inspect it after a test) |
| `client`             | extra `PgClient.make` pool settings             |

Migrations must use unqualified names (`users`, not `public.users`) so they land in the test schema. Tables that already exist in `public` (say, from local development) are invisible to the test. If you add `public` to `fallbackSearchPath` for an extension, an unqualified name that doesn't exist in the test schema yet can resolve to `public`, so keep it off unless you need it.

### Shared options

- `migrations`: any `effect/sql` Migrator loader. `fromSqlFileSystem(dir)` from `@effql/migrator` reads plain `NNNN_name.sql` files; `Migrator.fromRecord` and `Migrator.fromGlob` work too.
- `migrationsTable`: defaults to `effect_sql_migrations`.
- `seed`: an Effect run once after migrations.

### Helpers

- `TestDatabase.truncateAll()` empties every table in the current schema except the migrations table and restarts identities.
- `TestDatabase.migrate(options)` / `TestDatabase.layerMigrations(options)` run migrations and the seed against any `SqlClient` you built yourself.
