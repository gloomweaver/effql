# effql

[![CI](https://github.com/gloomweaver/effql/actions/workflows/ci.yml/badge.svg)](https://github.com/gloomweaver/effql/actions/workflows/ci.yml)
[![npm: @effql/cli](https://img.shields.io/npm/v/%40effql%2Fcli?label=%40effql%2Fcli)](https://www.npmjs.com/package/@effql/cli)

`effql` is a `sqlc`-style TypeScript code generator for Effect 4 (`effect` / `effect/sql`).

You write SQL; effql asks Postgres to describe each query (it never runs them) and emits Effect-native code built around `Schema` and `SqlSchema.*`. The generator is a single native binary written in Rust, distributed through npm.

## Installation

```bash
npm install -D @effql/cli
pnpm add -D @effql/cli
```

`@effql/cli` pulls in the prebuilt binary for your platform as an optional dependency (`@effql/cli-<os>-<arch>`): macOS arm64/x64, Linux arm64/x64 (static musl builds) and Windows x64. On anything else, build from source with `cargo install --path crates/effql` and point `EFFQL_BINARY` at the result.

Generated code targets Effect 4, so your app also needs `effect@^4` and a SQL driver such as `@effect/sql-pg@^4`:

```bash
npm install effect @effect/sql-pg
```

## CLI usage

```bash
npx effql init                      # writes effql.toml and sql/queries.sql
npx effql generate                  # analyzes queries and writes generated/index.ts
npx effql check                     # exits 1 if generated/index.ts is out of date (for CI)
npx effql check --from database     # check against db.url even when migrations are configured
npx effql check --check-plans       # also fails on sequential scans no index can avoid
npx effql prepare                   # writes the offline query cache .effql/ (commit it)
npx effql generate --offline        # generates from .effql/ without a database
npx effql generate --watch          # regenerates on every change to the config, queries or migrations
npx effql generate --config ./db/effql.toml
```

`--watch` keeps running: it regenerates whenever the config, a query file (new files matching the globs included), a migration or the offline cache changes, prints errors without exiting, and works with `--from`, `--offline` and `--check-plans`.

One-off without installing: `npx @effql/cli generate` or `pnpm dlx @effql/cli generate`.

## Config

`effql.toml` (or `effql.json` with the same keys) next to your SQL:

```toml
dialect = "postgres"
queries = ["./sql/**/*.sql"] # globs, relative to the config file
out_dir = "./generated"
# Optional: build the schema from <id>_<name>.sql migrations (see "Schema drift in CI").
# migrations = "./migrations"

[db]
# ${VAR} and ${VAR:-default} read environment variables.
url = "${DATABASE_URL:-postgres://postgres:postgres@127.0.0.1:5432/postgres}"
# Optional: server for the scratch database built from `migrations` (default: url).
# shadow_url = "${SHADOW_DATABASE_URL}"

# Optional: override the generated type for a Postgres type name.
[types.citext]
ts_type = "string"
schema = "Schema.String"
```

### TLS

`db.url` accepts libpq connection strings, as a URL or `key=value` pairs, and the libpq TLS settings:

| `sslmode`                   | Encrypts                  | Checks the certificate chain   | Checks the host name |
| --------------------------- | ------------------------- | ------------------------------ | -------------------- |
| `disable`                   | no                        | no                             | no                   |
| `allow`, `prefer` (default) | if the server supports it | no                             | no                   |
| `require`                   | yes                       | only when `sslrootcert` is set | no                   |
| `verify-ca`                 | yes                       | yes                            | no                   |
| `verify-full`               | yes                       | yes                            | yes                  |

`sslrootcert=/path/ca.pem` sets the trusted roots (default: the operating system store; `sslrootcert=system` asks for it explicitly). `sslcert` and `sslkey` add a client certificate. For example, a managed database with a public CA:

```toml
[db]
url = "postgres://app:${DB_PASSWORD}@db.example.com:5432/app?sslmode=verify-full"
```

TLS is built in (rustls), so the binary needs no OpenSSL.

## SQL example

```sql
-- name: CreateUser :one
INSERT INTO users (id, email, created_at)
VALUES (@id, @email, now())
RETURNING id, email, created_at;

-- name: GetUser :one
SELECT id, email, created_at
FROM users
WHERE id = @id;
```

Parameter types are inferred by Postgres, so casts such as `@id::uuid` are optional. `@` inside string literals, quoted identifiers, dollar-quoted strings and comments is ignored, and operators like `@>` and `<@` keep working.

| Annotation  | Generated wrapper         | Returns                                        |
| ----------- | ------------------------- | ---------------------------------------------- |
| `:one`      | `SqlSchema.findOne`       | the row; fails with `NoSuchElementError`       |
| `:maybeOne` | `SqlSchema.findOneOption` | `Option` of the row                            |
| `:many`     | `SqlSchema.findAll`       | array of rows                                  |
| `:nonEmpty` | `SqlSchema.findNonEmpty`  | non-empty array; fails on zero rows            |
| `:exec`     | `SqlSchema.void`          | `void`                                         |
| `:execrows` | `SqlSchema.findOne`       | number of rows an INSERT/UPDATE/DELETE changed |

### Nullable and list parameters

```sql
-- name: FindUsers :many
SELECT id, email FROM users
WHERE id IN (@ids[])                         -- ids: ReadonlyArray<UserId>
  AND (email = @email? OR @email? IS NULL)   -- email: string | null
  AND id NOT IN (@skip[]);                   -- skip: ReadonlyArray<UserId>
```

- `@name?` makes the parameter accept `null` (`Schema.NullOr(...)`). Postgres infers a parameter's type from its first use, so put `@email? IS NULL` after a comparison that fixes the type, or cast it (`@email?::text IS NULL`).
- `IN (@ids[])` sends the whole list as one array parameter: effql rewrites it to `= ANY($1)` (`NOT IN` to `<> ALL($1)`), so the statement stays the same whatever the list length, and an empty list matches nothing. `= ANY(@ids)` works too.

### Per-column overrides

`[types]` changes a Postgres type everywhere; `[columns]` changes one table column, in results and in parameters compared with or written to it. For json and jsonb columns, effql encodes parameters with `Schema.fromJsonString` around your schema:

```toml
[columns."users.settings"] # or "schema.table.column"
ts_type = "{ readonly theme: string }"
schema = "Schema.Struct({ theme: Schema.String })"
```

### One file per .sql file

```toml
layout = "per-file" # default "single": everything in out_dir/index.ts
import_extension = ".js" # default; ".ts" with allowImportingTsExtensions, "" for bundler resolution
```

`sql/users.sql` becomes `generated/users.ts`, brands and constraint errors go in `generated/shared.ts`, and `generated/index.ts` re-exports all of them. `generate` deletes generated files that are no longer produced; `check` reports them.

## Generated output shape

Generated modules export `*ParamsSchema`, `*ResultSchema`, `*Params` / `*Result` types, raw `*Sql` strings and executable `SqlSchema.*` wrappers:

```ts
export const CreateUserResultSchema = Schema.Struct({
  id: Schema.String.check(Schema.isGUID()),
  email: Schema.String,
  created_at: Schema.Date,
});

export const createUser = SqlSchema.findOne({
  Request: CreateUserParamsSchema,
  Result: CreateUserResultSchema,
  execute: (request) =>
    SqlClient.SqlClient.use((sql) => sql.unsafe(createUserSql, [request.id, request.email])),
});
```

`effql check` compares byte for byte, so exclude the output directory from your formatter.

## Type mapping

Schemas match what `@effect/sql-pg` 4 returns. That driver reads every result column in the binary format and has codecs only for built-in types, so for anything else effql has Postgres convert the column in the SQL it emits: extension and other non-built-in types come back as `::text`, arrays of enums or extension types as `::text[]`, and composite types as `to_jsonb(...)`. The query is wrapped as `WITH effql_result AS (<your query>) SELECT ... FROM effql_result` only when one of its columns needs this.

| Postgres                                                                                          | Result                                                                                                            | Parameter                                                |
| ------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------- |
| `int2`, `int4`, `float4`, `float8`, `oid`                                                         | `Schema.Number`                                                                                                   | same                                                     |
| `int8`, `time`                                                                                    | `Schema.BigInt`                                                                                                   | same                                                     |
| `numeric`, `text`, `varchar`, `char`, `name`, `date`, `timetz`, `inet`, `cidr`                    | `Schema.String`                                                                                                   | same                                                     |
| `uuid`                                                                                            | `Schema.String.check(Schema.isGUID())`                                                                            | same                                                     |
| `bool`                                                                                            | `Schema.Boolean`                                                                                                  | same                                                     |
| `timestamp`, `timestamptz`                                                                        | `Schema.Date`                                                                                                     | same                                                     |
| `bytea`                                                                                           | `Schema.Uint8Array`                                                                                               | same                                                     |
| `json`, `jsonb`                                                                                   | `Schema.Json`                                                                                                     | `Schema.fromJsonString(Schema.Json)` (sent as JSON text) |
| `interval`                                                                                        | `Schema.Struct({ months, days, microseconds: BigInt })`                                                           | same                                                     |
| built-in ranges and multiranges                                                                   | `Schema.Struct({ lower, upper, lowerInclusive, upperInclusive, empty })` (array for multiranges)                  | `Schema.String` (range literal such as `"[1,10)"`)       |
| enums                                                                                             | `Schema.Literals([...])`                                                                                          | same                                                     |
| arrays                                                                                            | `Schema.Array(element)`                                                                                           | same                                                     |
| domains                                                                                           | their base type                                                                                                   | same                                                     |
| pgvector `vector`, `halfvec`                                                                      | `Schema.fromJsonString(Schema.Array(Schema.Number))`                                                              | same (sent as `"[1,2,3]"`)                               |
| composite types                                                                                   | `Schema.Struct` of the fields' JSON forms (numbers, strings, booleans, nested structs; timestamps as ISO strings) | `Schema.String` (row literal)                            |
| anything else: `ltree`, `hstore`, `citext`, PostGIS `geometry`, `money`, `point`, `tsvector`, ... | `Schema.String` (the type's text form)                                                                            | `Schema.String`                                          |

Parameters that are plain strings are sent untyped, so Postgres parses them with the parameter type's own input function; that is why text forms work for extension types. For PostGIS, select `ST_AsGeoJSON(geom)` to get JSON instead of hex EWKB.

`[types.<name>]` in the config replaces the mapping for a type name (for results of converted types, the schema receives the text form).

## Branded types

Set `brands` to get [branded](https://effect.website/docs/schema/) ids, so a `PostId` cannot be passed where a `UserId` is expected:

```toml
brands = ["keys", "domains"] # `effql init` writes ["keys"]

[brand_names] # optional renames
"people.id" = "PersonId" # table.column or schema.table.column for keys
"email" = "EmailAddress" # a domain name for domains
```

- **keys** (the main mode): a single-column primary key becomes a brand named after the singular table and the column, `users.id` → `UserId`, `countries.code` → `CountryCode`. Every column that reaches that key through single-column foreign keys (`posts.author_id REFERENCES users (id)`) gets the same brand, in results and in parameters compared with, assigned to or inserted into it (`WHERE author_id = @author`, `= ANY(@ids)` gives `Schema.Array(UserId)`).
- **domains**: a `CREATE DOMAIN email AS text` column or parameter becomes `Email`. Postgres reports domain columns by their base type, so effql reads the declared type from the catalog.

Each brand is declared once at the top of the generated module:

```ts
export const UserId = Schema.String.check(Schema.isGUID()).pipe(Schema.brand("UserId"));
export type UserId = Schema.Schema.Type<typeof UserId>;
```

Make values with `Schema.decodeSync(UserId)(raw)`, or take them from query results. Expressions (`count(*)`, `u.id::text`) and parameters used in other ways stay unbranded.

## Constraint errors

With `constraint_errors = true` (written by `effql init`), every INSERT, UPDATE and DELETE query maps the constraint violations it can cause to typed errors, one `Schema.TaggedError` class per constraint, named after it:

```sql
-- name: CreateUser :exec
INSERT INTO users (id, email) VALUES (@id, @email);
```

```ts
export class UsersEmailKeyViolation extends Schema.TaggedError<UsersEmailKeyViolation>()(
  "UsersEmailKeyViolation",
  EffqlConstraintFields, // { table, constraint, detail? }
) {}

createUser({ id, email }).pipe(
  Effect.catchTag("UsersEmailKeyViolation", () => Effect.fail(new EmailTaken({ email }))),
);
```

The error channel of `createUser` gains `UsersPkeyViolation | UsersEmailKeyViolation`, so the compiler tells you which violations a write can raise. effql reads them from the catalog:

- INSERT and UPDATE: the primary key, unique, foreign key, check and exclusion constraints of the target table.
- UPDATE and DELETE: the foreign keys of other tables that reference the target table without `ON DELETE`/`ON UPDATE CASCADE`, `SET NULL` or `SET DEFAULT`. Postgres reports those on the referencing table, for example `CommentsPostIdFkeyViolation` for a DELETE from `posts`.

Other errors, and violations raised by triggers or by constraints on other tables, stay `SqlError`.

## Nullability

A result field is `Schema.NullOr(...)` unless effql can prove it is never NULL:

- a column of a table is non-null when it is declared `NOT NULL`, unless its table is on the nullable side of an outer join (the right side of `LEFT JOIN`, the left side of `RIGHT JOIN`, both sides of `FULL JOIN`, and anything nested inside them)
- `count(...)`, `exists (...)`, `IS [NOT] NULL` tests, literals, `now()` and `CURRENT_*`, `coalesce(...)` with a non-null argument, and `CASE` with non-null branches and an `ELSE` are non-null
- every other expression is nullable

The join analysis uses the real Postgres parser (pg_query), so it follows aliases, `*`, `alias.*` and `RETURNING` lists.

When effql cannot see it, override a column with a quoted alias suffix: `!` forces non-null, `?` forces nullable. The suffix is removed from the SQL that runs and from the field name:

```sql
-- name: ProfilesWithBio :many
SELECT u.id, p.bio AS "bio!"          -- WHERE filters out missing profiles
FROM users u LEFT JOIN profiles p ON p.user_id = u.id
WHERE p.user_id IS NOT NULL;
```

## Schema drift in CI

Set `migrations` to a directory of plain SQL migrations named like the Effect `Migrator` expects, `<id>_<name>.sql` (for example `0001_create_users.sql`). `effql generate` and `effql check` then build the schema from those files instead of trusting whatever is in `db.url`:

1. create an empty scratch database `effql_shadow_*` on the `db.shadow_url` server (default `db.url`), so the role needs `CREATEDB`;
2. run every migration in id order (each file is one batch and may hold several statements);
3. analyze the queries against it, then drop the scratch database.

`effql check` fails when a migration changed a table without the queries being regenerated. It prints a diff of the generated module, for example a column that became nullable:

```diff
 export const GetUserResultSchema = Schema.Struct({
   id: Schema.String.check(Schema.isGUID()),
-  email: Schema.String,
+  email: Schema.NullOr(Schema.String),
 });
```

A migration that removes something a query uses (a dropped column or table) fails with the query's file, line and the Postgres error. A broken migration fails with its file name. On GitHub Actions the failure is also reported as an annotation on the generated file.

### Without a Postgres server: PGlite

When the config has `migrations` but no `db.url` / `db.shadow_url`, or sets `[shadow] engine = "pglite"`, effql builds the schema in an in-memory [PGlite](https://pglite.dev) instead of a scratch database on a server. Local development and CI then need no running Postgres:

```bash
npm install -D @effql/cli @electric-sql/pglite @electric-sql/pglite-socket
```

```toml
queries = ["./sql/*.sql"]
out_dir = "./generated"
migrations = "./migrations"

[shadow]
engine = "pglite" # default when no db.url is set
extensions = ["vector"] # PGlite extensions your migrations CREATE
```

PGlite is Postgres compiled to WebAssembly, so it runs in Node: the `effql` npm launcher starts a small helper that serves PGlite over the Postgres wire protocol on a local port, and the native binary connects to it as to any server. Extensions load from `@electric-sql/pglite/contrib/<name>` or the `@electric-sql/pglite-<name>` package (`vector` is `@electric-sql/pglite-pgvector`).

Limits: PGlite ships a fixed set of extensions (no PostGIS), and tracks one Postgres major version that can differ from production. If a migration needs something PGlite lacks, set `db.shadow_url` (or `engine = "postgres"`) and use a real server, or generate from the offline cache.

Pass `--from database` to analyze against `db.url` instead, for example to check generated code against a staging database. Without `migrations` in the config, `db.url` is always used.

```yaml
jobs:
  effql:
    runs-on: ubuntu-latest
    services:
      postgres:
        image: postgres:19-alpine
        env:
          POSTGRES_PASSWORD: postgres
        ports: ["5432:5432"]
        options: --health-cmd "pg_isready -U postgres" --health-interval 1s --health-retries 30
    steps:
      - uses: actions/checkout@v7
      - run: npx effql check
        env:
          DATABASE_URL: postgres://postgres:postgres@127.0.0.1:5432/postgres
```

## Query plan checks

`effql check --check-plans` (or `generate --check-plans`) runs `EXPLAIN` on every query and reports the sequential scans that no index can avoid:

```text
sql/posts.sql:4: PostsByEditor: Seq Scan on posts with filter (editor_id = $1): no index serves it
effql: 1 plan warning(s); add an index, or mark the query with -- effql:allow-seq-scan
```

Dev and CI databases are nearly empty, so plain `EXPLAIN` would show sequential scans everywhere. effql plans with `enable_seqscan = off` instead: Postgres then uses an index whenever one fits, and a `Seq Scan` left in the plan means there is none. Plans are generic (`EXPLAIN (GENERIC_PLAN)` on Postgres 16+, a prepared statement forced to a generic plan before that), so they do not depend on parameter values, and nothing is executed.

Reported: a `Seq Scan` with a filter, and a `Seq Scan` that feeds a join. A full listing (`SELECT * FROM posts`) is not. `check` fails on any finding (as GitHub `::warning` annotations in Actions); `generate` only prints them. Silence an intentional scan with a comment in the query:

```sql
-- name: ExportPosts :many
-- effql:allow-seq-scan
SELECT * FROM posts WHERE created_at > @since;
```

The check needs a schema to EXPLAIN against: a database or migrations, not the offline cache.

## Offline mode

`effql prepare` describes every query and writes one JSON file per query to `.effql/` (`cache_dir` in the config), named by a hash of the query's SQL. Each file holds the parameter and column types, enum labels, domain bases, composite fields and nullability. Commit the directory: one file per query keeps merge conflicts rare.

`effql generate` and `effql check` then read the cache instead of connecting when:

- you pass `--offline` (or `--from cache`),
- `EFFQL_OFFLINE=true` is set, or
- the config has neither `db.url` (unset, or `${DATABASE_URL:-}` resolving to empty) nor `migrations`.

Offline generation fails on any query that is not in the cache, naming the query and asking for `effql prepare`. When `effql check` runs against a database or migrations and `.effql/` exists, it also fails if the cache is stale: a query changed, is missing, or the schema changed its description. So CI catches a forgotten `prepare`.

```yaml
- run: npx effql check --offline # no Postgres service needed
```

Type overrides (`[types]`) are applied when generating, not when preparing, so changing them needs no new `prepare`.

## Example project

See `examples/basic` for an end-to-end demo:

- `compose.yaml` starts Postgres on `127.0.0.1:54329`
- `migrations/*.sql` create and seed `users`, applied by `PgMigrator` through `@effql/migrator`
- `sql/queries.sql` defines CRUD queries
- `generated/index.ts` is committed generated output
- `src/httpApi.ts` and `src/server.ts` serve it with `effect/http-api`

```bash
cargo build --release
vp run @effql/example-basic#generate
vp run @effql/example-basic#start
```

Or run the full smoke test used by CI: `vp run example:smoke`.

## Testing against a database

`@effql/testing` gives your tests a migrated, isolated database in one line: an in-memory PGlite (`TestDatabase.layerPglite`) or a throwaway schema on a real Postgres server (`TestDatabase.layerPg`). See [packages/testing](packages/testing/README.md).

## Plain SQL migrations

`@effql/migrator` lets `PgMigrator` run numbered `.sql` files (`0001_init.sql`, `0002_add_posts.sql`, ...) instead of `.ts` modules, so the schema stays in SQL like the queries do:

```ts
import { PgMigrator } from "@effect/sql-pg";
import { fromSqlFileSystem } from "@effql/migrator";

const MigrationsLive = PgMigrator.layer({ loader: fromSqlFileSystem("./migrations") });
```

See [packages/migrator](packages/migrator/README.md) for naming rules and what runs inside the migration transaction.

## Status

Postgres only. Everything in this README is covered by tests against a real Postgres (and PGlite), including a round trip through `@effect/sql-pg` for every mapped type.

- Full config reference: [docs/configuration.md](docs/configuration.md)
- Coming from 0.1 (TypeScript core, Effect 3): [docs/migrating-from-0.1.md](docs/migrating-from-0.1.md)
- What changed: [CHANGELOG.md](CHANGELOG.md)

Known limitations:

- nullability does not follow `WHERE` filters (`WHERE x IS NOT NULL` still types `x` as nullable) or subqueries in `FROM`; use `AS "col!"` there
- constraint errors cover the written table and the foreign keys that point at it, not violations raised by triggers or deferred constraints at commit
- `--check-plans` reports sequential scans only; it does not judge join order or row estimates

## Repository layout

- `crates/effql` — the Rust CLI and library (config, SQL lexer, Postgres analysis, code generation)
- `packages/cli` — `@effql/cli`, a small Node launcher that runs the native binary
- `packages/testing` — `@effql/testing`, test database Layers (PGlite or an isolated Postgres schema)
- `packages/migrator` — `@effql/migrator`, a `PgMigrator` loader for plain `.sql` migration files
- `npm/cli-*` — per-platform packages that carry the binaries
- `examples/basic` — end-to-end example app

## Publishing

Publishing a GitHub release runs `.github/workflows/release.yml`, which:

- checks that the tag matches `Cargo.toml`, `packages/cli`, `packages/testing`, `packages/migrator` and every `npm/cli-*` version (`node scripts/prepare-npm.mjs check v0.2.0`)
- builds the binary on each platform
- copies the binaries into `npm/cli-*`, adds them to `@effql/cli` as `optionalDependencies`, and publishes the platform packages, then `@effql/cli`
- builds and publishes `@effql/testing`
- builds and publishes `@effql/migrator`

It needs an `NPM_TOKEN` repository secret with publish rights to the `@effql` scope.

## Development

```bash
cargo test                                   # unit tests
EFFQL_TEST_DATABASE_URL=postgres://postgres:postgres@127.0.0.1:54329/postgres cargo test   # plus Postgres integration tests
# TLS tests: a server with ssl = on using certificates from scripts/make-test-certs.sh <dir>
EFFQL_TEST_TLS_DATABASE_URL=postgres://postgres@localhost:5433/postgres EFFQL_TEST_TLS_CERTS=<dir> cargo test --test tls
cargo clippy --all-targets -- -D warnings
cargo fmt
vp install && vp check                       # JS: launcher, example, format
vp test                                      # @effql/migrator (set EFFQL_TEST_DATABASE_URL for PgMigrator tests)
vp run example:smoke
EFFQL_TEST_DATABASE_URL=... vp run @effql/testing#test   # test Layers (PGlite always, Postgres when the URL is set)
```

From inside this repository the `effql` launcher falls back to `target/release/effql` (then `target/debug`), so the example uses your local build.
