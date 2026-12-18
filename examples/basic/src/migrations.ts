import { NodeServices } from "@effect/platform-node";
import { PgMigrator } from "@effect/sql-pg";
import { fromSqlFileSystem } from "@effql/migrator";
import { Layer } from "effect";
import { fileURLToPath } from "node:url";
import { DatabaseLive } from "./httpApi.ts";

// Plain numbered SQL files (0001_create_users.sql, 0002_seed_users.sql, ...)
// run through Effect's own PgMigrator: same migrations table, locking and
// transaction as a .ts migration.
const migrationsDirectory = fileURLToPath(new URL("../migrations", import.meta.url));

export const MigrationsLive = PgMigrator.layer({
  loader: fromSqlFileSystem(migrationsDirectory),
}).pipe(Layer.provide(Layer.merge(DatabaseLive, NodeServices.layer)));
