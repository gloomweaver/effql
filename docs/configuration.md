# Configuration reference

effql reads `effql.toml` (or `effql.json` with the same keys) from the current directory, or the file given with `--config`. Paths are relative to the config file. String values can read environment variables with `${VAR}` and `${VAR:-default}`.

```toml
dialect = "postgres"
queries = ["./sql/**/*.sql"]
out_dir = "./generated"
layout = "single"
import_extension = ".js"
migrations = "./migrations"
cache_dir = ".effql"
brands = ["keys"]
constraint_errors = true

[db]
url = "${DATABASE_URL}"
shadow_url = "${SHADOW_DATABASE_URL:-}"

[shadow]
engine = "pglite"
extensions = ["vector"]

[brand_names]
"people.id" = "PersonId"

[types.citext]
ts_type = "string"
schema = "Schema.String"

[columns."users.settings"]
ts_type = "{ readonly theme: string }"
schema = "Schema.Struct({ theme: Schema.String })"
```

## Top-level keys

| Key                 | Default      | Meaning                                                                                                                                                                                                                            |
| ------------------- | ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `dialect`           | `"postgres"` | The only dialect.                                                                                                                                                                                                                  |
| `queries`           | required     | Globs of `.sql` files with `-- name: Name :mode` queries.                                                                                                                                                                          |
| `out_dir`           | required     | Directory for the generated TypeScript.                                                                                                                                                                                            |
| `layout`            | `"single"`   | `"single"`: one `index.ts`. `"per-file"`: one module per `.sql` file, `shared.ts` for brands and constraint errors, and an `index.ts` that re-exports everything.                                                                  |
| `import_extension`  | `".js"`      | Extension of imports between generated files with `layout = "per-file"`: `".js"` (Node ESM, `moduleResolution: nodenext`), `".ts"` (`allowImportingTsExtensions`) or `""` (bundler resolution).                                    |
| `migrations`        | none         | Directory of `<id>_<name>.sql` migrations. When set, `generate` and `check` build the schema from them in a scratch database instead of reading `db.url`.                                                                          |
| `cache_dir`         | `".effql"`   | Where `effql prepare` writes the offline query cache.                                                                                                                                                                              |
| `brands`            | `[]`         | `"keys"`: branded primary keys, shared by the foreign keys that reference them (`UserId`). `"domains"`: branded `CREATE DOMAIN` types.                                                                                             |
| `brand_names`       | `{}`         | Brand renames: `"table.column"` or `"schema.table.column"` for keys, a domain name for domains.                                                                                                                                    |
| `constraint_errors` | `false`      | Typed errors (`UsersEmailKeyViolation`) for the constraints INSERT, UPDATE and DELETE queries can violate.                                                                                                                         |
| `types`             | `{}`         | Per Postgres type: `ts_type` and `schema` to use instead of the built-in mapping. Keys are type names (`citext`, `my_enum`).                                                                                                       |
| `columns`           | `{}`         | Per table column (`"table.column"` or `"schema.table.column"`): `ts_type` and `schema` for results and for parameters compared with or written to the column. json/jsonb parameters get `Schema.fromJsonString` around the schema. |

## `[db]`

| Key          | Meaning                                                                                                                                                                           |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `url`        | Database the queries are described against. libpq URL or `key=value` string, including `sslmode`, `sslrootcert`, `sslcert` and `sslkey`. Optional with `migrations` or the cache. |
| `shadow_url` | Server where effql may create scratch `effql_shadow_*` databases for `migrations` (needs `CREATEDB`). Defaults to `url`.                                                          |

## `[shadow]`

| Key          | Default                                                               | Meaning                                                                                                                                                                        |
| ------------ | --------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `engine`     | `"postgres"` when `db.shadow_url` or `db.url` is set, else `"pglite"` | Where migrations run: a scratch database on a Postgres server, or an in-memory PGlite started through Node (install `@electric-sql/pglite` and `@electric-sql/pglite-socket`). |
| `extensions` | `[]`                                                                  | PGlite extensions to load, by `CREATE EXTENSION` name (`vector`, `pg_trgm`, `ltree`, ...).                                                                                     |

## Where the schema comes from

`generate` and `check` pick the first that applies, unless `--from database|migrations|cache` or `--offline` says otherwise:

1. `EFFQL_OFFLINE=true`: the offline cache.
2. `migrations` is set: a scratch database built from the migrations.
3. `db.url` is set: that database.
4. Otherwise: the offline cache.

## Query annotations

| Annotation  | Returns                                                     |
| ----------- | ----------------------------------------------------------- |
| `:one`      | the row; fails with `NoSuchElementError` when there is none |
| `:maybeOne` | `Option` of the row                                         |
| `:many`     | array of rows                                               |
| `:nonEmpty` | non-empty array; fails on zero rows                         |
| `:exec`     | `void`                                                      |
| `:execrows` | number of rows an INSERT, UPDATE or DELETE changed          |

In the SQL: `@name` is a parameter, `@name?` a nullable one, `IN (@ids[])` a list. `AS "col!"` forces a result column non-null and `AS "col?"` nullable. A `-- effql:allow-seq-scan` comment exempts the query from `--check-plans`.

## Commands

| Command          | Flags                                                                  |
| ---------------- | ---------------------------------------------------------------------- |
| `effql init`     | `--config <path>`                                                      |
| `effql generate` | `--config`, `--from <source>`, `--offline`, `--check-plans`, `--watch` |
| `effql check`    | `--config`, `--from <source>`, `--offline`, `--check-plans`            |
| `effql prepare`  | `--config`, `--from database\|migrations`                              |

## Environment variables

| Variable              | Meaning                                                            |
| --------------------- | ------------------------------------------------------------------ |
| `EFFQL_OFFLINE`       | `true` or `1`: read the offline cache, as `--offline`.             |
| `EFFQL_NODE`          | Node binary for the PGlite helper (the npm launcher sets it).      |
| `EFFQL_PGLITE_HELPER` | Path of `pglite-server.mjs` (the npm launcher sets it).            |
| `GITHUB_ACTIONS`      | When set, `check` also prints `::error` / `::warning` annotations. |
