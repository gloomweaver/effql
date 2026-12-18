/**
 * Plain `.sql` migrations for the Effect SQL migrator.
 *
 * Effect's built-in loaders (`fromFileSystem`, `fromGlob`) import `.ts` / `.js`
 * modules whose default export is an Effect. This module lets you keep
 * migrations as numbered SQL files instead (`0001_init.sql`,
 * `0002_add_posts.sql`, ...) and hand them to `PgMigrator` (or any other
 * `Migrator`-based runner) unchanged.
 *
 * @since 0.2.0
 */
import * as Effect from "effect/Effect";
import { FileSystem } from "effect/FileSystem";
import { Path } from "effect/Path";
import { MigrationError } from "effect/sql/Migrator";
import type { Loader, ResolvedMigration } from "effect/sql/Migrator";
import { SqlClient } from "effect/sql/SqlClient";
import type { SqlError } from "effect/sql/SqlError";
import { splitSqlStatements } from "./split.ts";

export { splitSqlStatements } from "./split.ts";

/**
 * One SQL migration file, with its contents.
 *
 * This is the loader-agnostic shape: anything that applies migrations (the
 * Effect migrator, a PGlite shadow database, a test harness) can consume it.
 *
 * @since 0.2.0
 */
export interface SqlMigrationSource {
  /** Numeric id parsed from the file name, e.g. `1` for `0001_init.sql`. */
  readonly id: number;
  /** Name parsed from the file name, e.g. `init` for `0001_init.sql`. */
  readonly name: string;
  /** The file name (or record key) the migration came from. */
  readonly fileName: string;
  /** The SQL text of the migration. */
  readonly sql: string;
}

const fileNamePattern = /^(?:.*[\\/])?(\d+)_([^.\\/]+)\.sql$/;

/**
 * Parses a migration file name of the form `<id>_<name>.sql`.
 *
 * Leading directories are ignored, the id is any run of digits (leading zeros
 * allowed) and the name may not contain dots, so `0001_init.down.sql` and
 * `README.md` do not match. Returns `undefined` for names that do not match.
 *
 * @since 0.2.0
 */
export const parseMigrationFileName = (
  fileName: string,
): { readonly id: number; readonly name: string } | undefined => {
  const match = fileNamePattern.exec(fileName);
  if (match === null) {
    return undefined;
  }
  return { id: Number(match[1]), name: match[2]! };
};

const baseName = (fileName: string) => fileName.replace(/^.*[\\/]/, "");

const checkDuplicates = <A extends { readonly id: number; readonly fileName: string }>(
  entries: ReadonlyArray<A>,
): Effect.Effect<ReadonlyArray<A>, MigrationError> => {
  const seen = new Map<number, string>();
  for (const entry of entries) {
    const previous = seen.get(entry.id);
    if (previous !== undefined) {
      return Effect.fail(
        new MigrationError({
          kind: "Duplicates",
          message: `Duplicate migration id ${entry.id}: "${previous}" and "${baseName(entry.fileName)}"`,
        }),
      );
    }
    seen.set(entry.id, baseName(entry.fileName));
  }
  return Effect.succeed(entries);
};

const sortById = <A extends { readonly id: number }>(entries: ReadonlyArray<A>) =>
  [...entries].sort((a, b) => a.id - b.id);

/**
 * Turns SQL text into a migration Effect.
 *
 * `@effect/sql-pg` 4 sends every query with the extended protocol, which takes
 * one statement at a time, so the text is split with `splitSqlStatements` and
 * the statements run in order. A file may hold any number of statements,
 * dollar-quoted function bodies and `DO` blocks. Inside `PgMigrator` they run
 * in the migrator's transaction, so statements that cannot run in a transaction
 * (such as `CREATE INDEX CONCURRENTLY`) will fail. Blank files and files with
 * only comments are a no-op.
 *
 * @since 0.2.0
 */
export const sqlMigration = (text: string): Effect.Effect<void, SqlError, SqlClient> =>
  Effect.gen(function* () {
    const statements = splitSqlStatements(text);
    if (statements.length === 0) {
      return;
    }
    const sql = yield* SqlClient;
    for (const statement of statements) {
      yield* sql.unsafe(statement).unprepared;
    }
  });

const listDirectory = Effect.fnUntraced(function* (directory: string) {
  const fs = yield* FileSystem;
  const path = yield* Path;
  const files = yield* Effect.mapError(
    fs.readDirectory(directory),
    (cause) =>
      new MigrationError({
        kind: "Failed",
        cause,
        message: `Failed to read migrations directory "${directory}"`,
      }),
  );
  const entries = files.flatMap((fileName) => {
    const parsed = parseMigrationFileName(fileName);
    return parsed === undefined
      ? []
      : [{ ...parsed, fileName, path: path.join(directory, fileName) }];
  });
  return sortById(yield* checkDuplicates(entries));
});

const readFile = (fs: FileSystem, file: { readonly path: string; readonly fileName: string }) =>
  Effect.mapError(
    fs.readFileString(file.path),
    (cause) =>
      new MigrationError({
        kind: "ImportError",
        cause,
        message: `Could not read migration "${file.fileName}"`,
      }),
  );

/**
 * Reads every `<id>_<name>.sql` file in a directory, sorted by id.
 *
 * Use this when you need the SQL text itself, for example to apply the same
 * migrations to a PGlite shadow database. Fails with a `MigrationError` if the
 * directory cannot be read, a file cannot be read, or two files share an id.
 *
 * @since 0.2.0
 */
export const readSqlMigrations = Effect.fnUntraced(function* (directory: string) {
  const fs = yield* FileSystem;
  const files = yield* listDirectory(directory);
  return yield* Effect.forEach(files, (file) =>
    Effect.map(readFile(fs, file), (sql): SqlMigrationSource => ({
      id: file.id,
      name: file.name,
      fileName: file.fileName,
      sql,
    })),
  );
});

/**
 * A `Migrator` loader for a directory of `<id>_<name>.sql` files.
 *
 * Drop-in replacement for `PgMigrator.fromFileSystem` when your migrations are
 * plain SQL. Files are only read when the migrator decides to run them.
 *
 * ```ts
 * import { NodeServices } from "@effect/platform-node"
 * import { PgMigrator } from "@effect/sql-pg"
 * import { fromSqlFileSystem } from "@effql/migrator"
 *
 * const MigratorLive = PgMigrator.layer({
 *   loader: fromSqlFileSystem("./migrations"),
 * }).pipe(Layer.provide(NodeServices.layer))
 * ```
 *
 * @since 0.2.0
 */
export const fromSqlFileSystem = (directory: string): Loader<FileSystem | Path> =>
  Effect.gen(function* () {
    const fs = yield* FileSystem;
    const files = yield* listDirectory(directory);
    return files.map((file): ResolvedMigration => [
      file.id,
      file.name,
      Effect.map(readFile(fs, file), sqlMigration),
    ]);
  });

/**
 * A `Migrator` loader for SQL text you already have in memory, keyed by file
 * name or path. Keys that do not match `<id>_<name>.sql` are ignored.
 *
 * Useful with bundlers that inline files, for example Vite:
 *
 * ```ts
 * const loader = fromSqlRecord(
 *   import.meta.glob("./migrations/*.sql", { query: "?raw", import: "default", eager: true }),
 * )
 * ```
 *
 * @since 0.2.0
 */
export const fromSqlRecord = (migrations: Readonly<Record<string, string>>): Loader =>
  Effect.map(checkDuplicates(sqlMigrationsFromRecord(migrations)), (sources) =>
    sortById(sources).map((source): ResolvedMigration => [
      source.id,
      source.name,
      Effect.succeed(sqlMigration(source.sql)),
    ]),
  );

/**
 * Converts an in-memory record of SQL files into sorted `SqlMigrationSource`s,
 * ignoring keys that do not match `<id>_<name>.sql`. Does not check for
 * duplicate ids.
 *
 * @since 0.2.0
 */
export const sqlMigrationsFromRecord = (
  migrations: Readonly<Record<string, string>>,
): ReadonlyArray<SqlMigrationSource> =>
  sortById(
    Object.entries(migrations).flatMap(([fileName, sql]) => {
      const parsed = parseMigrationFileName(fileName);
      return parsed === undefined ? [] : [{ ...parsed, fileName, sql }];
    }),
  );
