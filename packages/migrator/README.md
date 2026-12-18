# @effql/migrator

Run plain numbered `.sql` files as [Effect SQL](https://effect.website) migrations.

Effect's built-in migration loaders (`PgMigrator.fromFileSystem`, `Migrator.fromGlob`) import `.ts` / `.js` modules whose default export is an Effect. If your schema lives in SQL anyway, that is a wrapper file per migration. This package gives the same migrator a loader for SQL files:

```text
migrations/
  0001_create_users.sql
  0002_add_posts.sql
  0003_seed.sql
```

It is only a loader. Ordering, the `effect_sql_migrations` table, the advisory `LOCK TABLE`, the single transaction around a batch and schema dumps all stay in `PgMigrator`.

## Install

```bash
pnpm add @effql/migrator effect @effect/sql-pg @effect/platform-node
```

Requires `effect` 4.2 or later.

## Usage

```ts
import { NodeServices } from "@effect/platform-node";
import { PgClient, PgMigrator } from "@effect/sql-pg";
import { fromSqlFileSystem } from "@effql/migrator";
import { Layer, Redacted } from "effect";

const DatabaseLive = PgClient.layer({ url: Redacted.make(process.env.DATABASE_URL!) });

export const MigrationsLive = PgMigrator.layer({
  loader: fromSqlFileSystem("./migrations"),
}).pipe(Layer.provide(Layer.merge(DatabaseLive, NodeServices.layer)));
```

Or run it once and get back what was applied:

```ts
const applied = yield * PgMigrator.run({ loader: fromSqlFileSystem("./migrations") });
// [[1, "create_users"], [2, "add_posts"], [3, "seed"]]
```

### Bundled SQL (Vite, edge runtimes)

When there is no filesystem at runtime, inline the files and use `fromSqlRecord`:

```ts
import { fromSqlRecord } from "@effql/migrator";

const loader = fromSqlRecord(
  import.meta.glob("./migrations/*.sql", { query: "?raw", import: "default", eager: true }),
);
```

## File naming

`<id>_<name>.sql`, the same rule as Effect's `fromFileSystem`:

- `id` is one or more digits; leading zeros are fine and ids sort numerically (`0002` runs before `0010`).
- `name` may not contain a dot, so `0001_init.down.sql`, `README.md` and `init.sql` are ignored.
- Two files with the same id fail with `MigrationError` (`kind: "Duplicates"`).
- Ids at or below the latest applied migration are skipped, as with any `PgMigrator` loader. Never renumber an applied file.

## How a file runs

`@effect/sql-pg` 4 uses only the extended query protocol, which accepts one statement per query. Each file is split into statements with `splitSqlStatements`, which understands quoted strings (including `E'...'`), quoted identifiers, dollar-quoted bodies (`$$`, `$tag$`), line and nested block comments, and `BEGIN ATOMIC ... END` function bodies. The statements then run in order on the migrator's connection.

Things to know:

- A batch of pending migrations runs in **one transaction**. If any statement fails, nothing from the batch is committed. Statements that refuse to run in a transaction (`CREATE INDEX CONCURRENTLY`, `VACUUM`) will fail, and a value added with `ALTER TYPE ... ADD VALUE` cannot be used later in the same batch. Run those outside the migrator or in a later batch.
- psql meta-commands (`\i`, `\set`, `\copy`) and `COPY ... FROM stdin` data blocks are not supported.
- A file with only comments or whitespace is recorded as applied and does nothing.

## API

| Export                             | What it does                                                                                      |
| ---------------------------------- | ------------------------------------------------------------------------------------------------- |
| `fromSqlFileSystem(dir)`           | `Migrator.Loader` for a directory. Needs `FileSystem` and `Path`. Reads a file only when it runs. |
| `fromSqlRecord(record)`            | `Migrator.Loader` for `{ [fileName]: sqlText }` already in memory.                                |
| `readSqlMigrations(dir)`           | Reads the directory into sorted `SqlMigrationSource { id, name, fileName, sql }` values.          |
| `sqlMigrationsFromRecord(record)`  | Same, for an in-memory record.                                                                    |
| `sqlMigration(text)`               | The `Effect<void, SqlError, SqlClient>` that runs one file's SQL.                                 |
| `splitSqlStatements(text)`         | Splits a script into statements.                                                                  |
| `parseMigrationFileName(fileName)` | `{ id, name }` for a valid file name, otherwise `undefined`.                                      |

`readSqlMigrations` and `sqlMigrationsFromRecord` are there for tools that apply the same files somewhere else, such as a throwaway test or shadow database.

## Development

```bash
vp test                                                          # unit tests
EFFQL_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:5432/postgres vp test  # plus PgMigrator integration tests
```

The integration tests create and drop a temporary database on that server.
