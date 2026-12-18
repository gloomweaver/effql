/**
 * Zero-boilerplate test databases for Effect SQL.
 *
 * Each Layer boots an isolated Postgres database for your tests, runs your
 * migrations into it and provides a ready `SqlClient`. When the Layer's scope
 * closes, everything it created is torn down again.
 *
 * - {@link layerPg}: a fresh, randomly named schema inside a real Postgres
 *   server. Tests that build their own Layer never see each other's rows, so
 *   they can run in parallel against one server.
 * - {@link layerPglite}: an in-memory PGlite (Postgres compiled to WASM).
 *   Needs no server at all, which makes it the easiest option for CI.
 *
 * @since 0.2.0
 */
import type { PgPoolConfig } from "@effect/sql-pg/PgClient";
import type { PgliteClientConfig } from "@effect/sql-pglite/PgliteClient";
import { randomBytes } from "node:crypto";
import * as Config from "effect/Config";
import * as Data from "effect/Data";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Redacted from "effect/Redacted";
import * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";
import type { SqlError } from "effect/sql/SqlError";

/**
 * Options shared by every test database Layer.
 *
 * @since 0.2.0
 */
export interface MigrationOptions<R = never> {
  /**
   * Where the migrations come from. Any `effect/sql` Migrator loader works:
   * `fromSqlFileSystem("./migrations")` from `@effql/migrator` for plain
   * `.sql` files, `Migrator.fromRecord({...})` for inline Effects, or
   * `Migrator.fromGlob(import.meta.glob(...))`. Omit it to start empty.
   */
  readonly migrations?: Migrator.Loader<R> | undefined;
  /** Name of the table that records applied migrations. Default `effect_sql_migrations`. */
  readonly migrationsTable?: string | undefined;
  /**
   * Runs once after the migrations, for seed data or anything else every
   * test in the Layer should see.
   */
  readonly seed?: Effect.Effect<unknown, unknown, SqlClient.SqlClient> | undefined;
}

/**
 * Options for {@link layerPg}.
 *
 * @since 0.2.0
 */
export interface PgOptions<R = never> extends MigrationOptions<R> {
  /**
   * Connection URL of the Postgres server to create the schema in. Defaults
   * to the `EFFQL_TEST_DATABASE_URL` environment variable, then `DATABASE_URL`.
   */
  readonly url?: string | Redacted.Redacted | undefined;
  /** Prefix of the random schema name. Default `effql_test`. */
  readonly schemaPrefix?: string | undefined;
  /**
   * Schemas searched after the test schema, for extensions or shared objects
   * that live there, e.g. `["public"]`. Default `[]`, so only the test schema
   * and `pg_catalog` are visible: an unqualified name in a migration or test
   * can never reach a table in `public`.
   */
  readonly fallbackSearchPath?: ReadonlyArray<string> | undefined;
  /** Keep the schema after the Layer closes, to inspect it by hand. Default `false`. */
  readonly keepSchema?: boolean | undefined;
  /** Extra pool settings passed to `PgClient.make`. */
  readonly client?: Omit<PgPoolConfig, "url"> | undefined;
}

/**
 * Options for {@link layerPglite}.
 *
 * @since 0.2.0
 */
export interface PgliteOptions<R = never> extends MigrationOptions<R> {
  /** Settings passed to `PgliteClient.make`, such as `extensions` or `dataDir`. */
  readonly client?: PgliteClientConfig.Create | undefined;
}

/**
 * Error raised when a test database cannot be prepared: no URL configured,
 * an invalid schema name, or a failing seed.
 *
 * @since 0.2.0
 */
export class TestDatabaseError extends Data.TaggedError("TestDatabaseError")<{
  readonly message: string;
  readonly cause?: unknown;
}> {}

const defaultMigrationsTable = "effect_sql_migrations";

const identifierPattern = /^[A-Za-z_][A-Za-z0-9_]*$/;

const quoteIdent = (name: string) => `"${name.replaceAll('"', '""')}"`;

const randomSchemaName = (prefix: string) => `${prefix}_${randomBytes(6).toString("hex")}`;

// The drivers are optional peers: load them only when their Layer is built, so
// PGlite users don't need @effect/sql-pg installed and vice versa.
const importPeer = <A>(name: string, load: () => Promise<A>) =>
  Effect.tryPromise({
    try: load,
    catch: (cause) =>
      new TestDatabaseError({
        message: `${name} is not installed. Add it as a dev dependency.`,
        cause,
      }),
  });

const defaultUrl = Config.Redacted("EFFQL_TEST_DATABASE_URL").pipe(
  Config.orElse(() => Config.Redacted("DATABASE_URL")),
);

const resolveUrl = (url: PgOptions["url"]) =>
  url === undefined
    ? Effect.gen(function* () {
        return yield* defaultUrl;
      }).pipe(
        Effect.mapError(
          (cause) =>
            new TestDatabaseError({
              message:
                "TestDatabase.layerPg needs a Postgres URL: pass `url` or set EFFQL_TEST_DATABASE_URL",
              cause,
            }),
        ),
      )
    : Effect.succeed(typeof url === "string" ? Redacted.make(url) : url);

/**
 * Runs the migrations, then the seed, against the `SqlClient` in context.
 *
 * Use it on its own to migrate a client you built yourself, or to add a
 * second batch of migrations on top of one of the Layers in this module.
 *
 * @since 0.2.0
 */
export const migrate = <R = never>(
  options: MigrationOptions<R>,
): Effect.Effect<
  ReadonlyArray<readonly [id: number, name: string]>,
  Migrator.MigrationError | SqlError | TestDatabaseError,
  SqlClient.SqlClient | R
> =>
  Effect.gen(function* () {
    const applied =
      options.migrations === undefined
        ? []
        : yield* Migrator.make({})({
            loader: options.migrations,
            table: options.migrationsTable,
          });
    if (options.seed !== undefined) {
      yield* options.seed.pipe(
        Effect.mapError(
          (cause) => new TestDatabaseError({ message: "Seeding the test database failed", cause }),
        ),
      );
    }
    return applied;
  });

/**
 * A Layer that runs {@link migrate} against the `SqlClient` it is given.
 *
 * @since 0.2.0
 */
export const layerMigrations = <R = never>(
  options: MigrationOptions<R>,
): Layer.Layer<
  never,
  Migrator.MigrationError | SqlError | TestDatabaseError,
  SqlClient.SqlClient | R
> => Layer.effectDiscard(migrate(options));

/**
 * Creates a fresh schema with a random name in a real Postgres server, points
 * the client's `search_path` at it, runs the migrations and provides
 * `PgClient` and `SqlClient`. The schema is dropped (`CASCADE`) when the
 * Layer's scope closes.
 *
 * Every build of the Layer gets its own schema, so provide it per test for a
 * clean database each time, or once per file and call {@link truncateAll}
 * between tests for speed.
 *
 * Migrations must not name a schema explicitly (`public.users`), or they will
 * write outside the test schema.
 *
 * @since 0.2.0
 */
export const layerPg = <R = never>(
  options: PgOptions<R> = {},
): Layer.Layer<
  import("@effect/sql-pg/PgClient").PgClient | SqlClient.SqlClient,
  SqlError | Migrator.MigrationError | TestDatabaseError,
  R
> =>
  Layer.unwrap(
    Effect.gen(function* () {
      const PgClient = yield* importPeer("@effect/sql-pg", () => import("@effect/sql-pg/PgClient"));
      const prefix = options.schemaPrefix ?? "effql_test";
      if (!identifierPattern.test(prefix)) {
        return yield* new TestDatabaseError({
          message: `schemaPrefix must be a plain SQL identifier, got ${JSON.stringify(prefix)}`,
        });
      }
      // Named here, once per build of the Layer, so the migrations below can
      // pin their bookkeeping table to it.
      const schema = randomSchemaName(prefix);

      const client = PgClient.layerFrom(
        Effect.gen(function* () {
          const url = yield* resolveUrl(options.url);

          // A one-connection admin client owns the schema's lifetime. It is
          // acquired first, so it closes last, after the DROP has run.
          const admin = yield* PgClient.make({ ...options.client, url, maxConnections: 1 });
          yield* admin.unsafe(`CREATE SCHEMA ${quoteIdent(schema)}`).unprepared;
          if (options.keepSchema !== true) {
            yield* Effect.addFinalizer(() =>
              admin
                .unsafe(`DROP SCHEMA IF EXISTS ${quoteIdent(schema)} CASCADE`)
                .unprepared.pipe(Effect.ignore),
            );
          }

          const searchPath = [schema, ...(options.fallbackSearchPath ?? [])]
            .map(quoteIdent)
            .join(", ");
          return yield* PgClient.make({
            ...options.client,
            url,
            startupParameters: { ...options.client?.startupParameters, search_path: searchPath },
          });
        }),
      );

      // Qualify the migrations table with the test schema. The Migrator looks
      // it up with to_regclass, which follows search_path, so an unqualified
      // name could pick up a migrations table in a fallback schema and skip
      // migrations that never ran here.
      const table = options.migrationsTable ?? defaultMigrationsTable;
      const migrationsTable = table.includes(".") ? table : `${schema}.${table}`;
      return Layer.provideMerge(layerMigrations({ ...options, migrationsTable }), client);
    }),
  );

/**
 * Boots an in-memory PGlite database, runs the migrations and provides
 * `PgliteClient` and `SqlClient`. Nothing is shared between builds of the
 * Layer, and no Postgres server is needed.
 *
 * Requires the optional peer dependency `@effect/sql-pglite`.
 *
 * @since 0.2.0
 */
export const layerPglite = <R = never>(
  options: PgliteOptions<R> = {},
): Layer.Layer<
  import("@effect/sql-pglite/PgliteClient").PgliteClient | SqlClient.SqlClient,
  SqlError | Migrator.MigrationError | TestDatabaseError,
  R
> =>
  Layer.unwrap(
    importPeer("@effect/sql-pglite", () => import("@effect/sql-pglite/PgliteClient")).pipe(
      Effect.map((PgliteClient) =>
        Layer.provideMerge(layerMigrations(options), PgliteClient.layer(options.client ?? {})),
      ),
    ),
  );

/**
 * Empties every table in the current schema except the migrations table,
 * restarting identity columns. Call it between tests that share one Layer.
 *
 * @since 0.2.0
 */
export const truncateAll = (
  options: { readonly migrationsTable?: string | undefined } = {},
): Effect.Effect<void, SqlError, SqlClient.SqlClient> =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const rows = yield* sql<{ readonly tablename: string }>`
      SELECT tablename FROM pg_catalog.pg_tables
      WHERE schemaname = current_schema()
        AND tablename <> ${options.migrationsTable ?? defaultMigrationsTable}
    `.withoutTransform;
    if (rows.length === 0) return;
    const tables = rows.map((row) => quoteIdent(row.tablename)).join(", ");
    yield* sql.unsafe(`TRUNCATE TABLE ${tables} RESTART IDENTITY CASCADE`).unprepared;
  });
