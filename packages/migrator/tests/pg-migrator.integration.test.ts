import { NodeServices } from "@effect/platform-node";
import { PgClient, PgMigrator } from "@effect/sql-pg";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Redacted from "effect/Redacted";
import { SqlClient } from "effect/sql/SqlClient";
import { randomUUID } from "node:crypto";
import { fileURLToPath } from "node:url";
import { expect, test } from "vite-plus/test";
import { fromSqlFileSystem, fromSqlRecord } from "../src/index.ts";

// Set EFFQL_TEST_DATABASE_URL to a Postgres server the test may create databases on.
const baseUrl = process.env.EFFQL_TEST_DATABASE_URL;
const fixtures = fileURLToPath(new URL("./fixtures/migrations", import.meta.url));

const pg = (url: string) => PgClient.layer({ url: Redacted.make(url) });

const withDatabase = async (body: (url: string) => Promise<void>) => {
  const name = `effql_migrator_${randomUUID().replaceAll("-", "")}`;
  const admin = (statement: string) =>
    Effect.runPromise(
      Effect.gen(function* () {
        const sql = yield* SqlClient;
        yield* sql.unsafe(statement).unprepared;
      }).pipe(Effect.provide(pg(baseUrl!))),
    );
  await admin(`CREATE DATABASE ${name}`);
  try {
    const url = new URL(baseUrl!);
    url.pathname = `/${name}`;
    await body(url.toString());
  } finally {
    await admin(`DROP DATABASE IF EXISTS ${name} WITH (FORCE)`);
  }
};

const runIn = <A, E>(
  url: string,
  effect: Effect.Effect<A, E, SqlClient | PgClient.PgClient | NodeServices.NodeServices>,
) => Effect.runPromise(effect.pipe(Effect.provide(Layer.merge(pg(url), NodeServices.layer))));

test.skipIf(baseUrl === undefined)("PgMigrator runs plain .sql files once, in order", async () => {
  await withDatabase(async (url) => {
    const applied = await runIn(url, PgMigrator.run({ loader: fromSqlFileSystem(fixtures) }));
    expect(applied).toEqual([
      [1, "init"],
      [2, "add_posts"],
      [10, "seed"],
    ]);

    // Dollar-quoted function bodies and triggers from 0001 work: the seed email was lowercased.
    const rows = await runIn(
      url,
      Effect.gen(function* () {
        const sql = yield* SqlClient;
        return yield* sql<{ email: string }>`SELECT email FROM users`;
      }),
    );
    expect(rows).toEqual([{ email: "ada@example.com" }]);

    const again = await runIn(url, PgMigrator.run({ loader: fromSqlFileSystem(fixtures) }));
    expect(again).toEqual([]);
  });
});

test.skipIf(baseUrl === undefined)(
  "a failing .sql migration rolls back the whole batch",
  async () => {
    await withDatabase(async (url) => {
      const error = await runIn(
        url,
        Effect.flip(
          PgMigrator.run({
            loader: fromSqlRecord({
              "0001_ok.sql": "CREATE TABLE kept_if_committed (id int);",
              "0002_broken.sql": "CREATE TABLE broken (id int); SELECT * FROM missing_table;",
            }),
          }),
        ),
      );
      expect(error._tag).toBe("MigrationError");
      expect(error.message).toContain("broken");

      const tables = await runIn(
        url,
        Effect.gen(function* () {
          const sql = yield* SqlClient;
          return yield* sql<{
            name: string;
          }>`SELECT tablename AS name FROM pg_tables WHERE schemaname = 'public'`;
        }),
      );
      expect(tables.map((t) => t.name)).not.toContain("kept_if_committed");
      expect(tables.map((t) => t.name)).not.toContain("broken");
    });
  },
);

test.skipIf(baseUrl === undefined)("comment-only .sql files are a no-op", async () => {
  await withDatabase(async (url) => {
    const applied = await runIn(
      url,
      PgMigrator.run({
        loader: fromSqlRecord({ "1_empty.sql": "-- nothing yet\n/* later */\n" }),
      }),
    );
    expect(applied).toEqual([[1, "empty"]]);
  });
});
