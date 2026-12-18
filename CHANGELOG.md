# Changelog

## Unreleased (1.0.0)

Everything since 0.2.0. See [docs/migrating-from-0.1.md](docs/migrating-from-0.1.md) when coming from 0.1.

### Added

- **TLS**: libpq `sslmode` (`disable` to `verify-full`), `sslrootcert`, `sslcert` and `sslkey` in `db.url` and `db.shadow_url`, with rustls (no OpenSSL).
- **Nullability inference** from outer joins, CTEs, `RETURNING` and expressions (`count(*)`, `coalesce`, literals, ...), plus `AS "col!"` / `AS "col?"` overrides.
- **Offline mode**: `effql prepare` writes `.effql/query-<hash>.json`; `generate --offline`, `--from cache`, `EFFQL_OFFLINE=true`, or no `db.url` generate from it. `check` fails when the cache is stale.
- **PGlite shadow database**: `[shadow] engine = "pglite"` builds the schema from migrations without a Postgres server, with `extensions`.
- **Type mapping** for every type `@effect/sql-pg` 4 can return: bytea, json, interval, inet, ranges, composite types (via `to_jsonb`), extension types such as pgvector, ltree, hstore and citext (via `::text`).
- **Branded types**: `brands = ["keys"]` gives `UserId` for `users.id` and every foreign key that reaches it; `"domains"` brands `CREATE DOMAIN` types; `[brand_names]` renames.
- **Typed constraint errors**: `constraint_errors = true` maps unique, primary key, foreign key, check and exclusion violations of a write to `Schema.TaggedError` classes such as `UsersEmailKeyViolation`.
- **`--check-plans`**: EXPLAIN every query with sequential scans disabled and report scans no index can serve; `-- effql:allow-seq-scan` opts a query out.
- **Parameters**: `@name?` (nullable), `IN (@ids[])` / `NOT IN (@ids[])` (one array parameter).
- **Modes**: `:nonEmpty` (`SqlSchema.findNonEmpty`) and `:execrows` (rows changed).
- **`[columns."table.column"]`** type overrides.
- **`layout = "per-file"`**: one module per `.sql` file plus `shared.ts` and an `index.ts` barrel; stale generated files are removed by `generate` and reported by `check`.
- **`generate --watch`**.
- `scripts/prepare-npm.mjs version <x.y.z>` sets the version in every package, `Cargo.toml` and `Cargo.lock`.

### Changed

- The offline cache format is versioned; caches from earlier builds are rejected with a message to run `effql prepare`.
- `effql init` writes `brands = ["keys"]` and `constraint_errors = true`.
- The example app uses the `UserId` brand and answers 409 for a duplicate email.

## 0.2.0

- Core rewritten in Rust and shipped as native binaries through `@effql/cli`; config moved to `effql.toml` / `effql.json`.
- Output targets Effect 4 (`effect/sql`); Effect 3 output dropped.
- Schema drift detection from migrations (`migrations`, `db.shadow_url`, `effql check`).
- `@effql/testing` (test database Layers) and `@effql/migrator` (plain `.sql` migrations for `PgMigrator`).

## 0.1.1

- First release: TypeScript core (`@effql/core`), Effect 3 output.
