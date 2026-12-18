# Migrating from effql 0.1

effql 0.1 was a TypeScript library (`@effql/core`) that generated Effect 3 code. Since 0.2 the core is a native binary (written in Rust) shipped inside `@effql/cli`, and the output targets Effect 4.

## 1. Dependencies

```bash
pnpm remove @effql/core
pnpm add -D @effql/cli
pnpm add effect@^4.2 @effect/sql-pg@^4.2
```

`@effect/sql` is gone: Effect 4 ships SQL in `effect/sql`. Generated code imports `SqlClient` and `SqlSchema` from there.

## 2. Config

`effql.config.ts` with `defineConfig()` becomes `effql.toml` (or `effql.json`). `effql init` writes a fresh one.

| 0.1 (`effql.config.ts`)                  | 1.0 (`effql.toml`)               |
| ---------------------------------------- | -------------------------------- |
| `dialect: "postgres"`                    | `dialect = "postgres"`           |
| `queries: ["./sql/**/*.sql"]`            | `queries = ["./sql/**/*.sql"]`   |
| `outDir: "./generated"`                  | `out_dir = "./generated"`        |
| `db: { url: process.env.DATABASE_URL! }` | `[db]` `url = "${DATABASE_URL}"` |

Everything else is new and optional; see [configuration.md](./configuration.md).

## 3. Generated code

| 0.1 (Effect 3)                             | 1.0 (Effect 4)                                                      |
| ------------------------------------------ | ------------------------------------------------------------------- |
| `SqlSchema.single`                         | `SqlSchema.findOne` (`:one`, fails with `NoSuchElementError`)       |
| `SqlSchema.findOne`                        | `SqlSchema.findOneOption` (`:maybeOne`, returns `Option`)           |
| `Schema.UUID`                              | `Schema.String.check(Schema.isGUID())`, or a brand such as `UserId` |
| `Schema.DateFromSelf`                      | `Schema.Date`                                                       |
| `Effect.flatMap(SqlClient.SqlClient, ...)` | `SqlClient.SqlClient.use(...)`                                      |

Call sites that handled `NoSuchElementException` now see `NoSuchElementError`.

## 4. Queries

Casts such as `@id::uuid` are no longer needed: Postgres infers parameter types. Existing casts keep working.

Nullability is now inferred from the catalog, outer joins and expressions. A column that 0.1 typed as nullable may now be non-null (`count(*)`, `coalesce(x, 0)`, inner-joined columns), so some `Schema.NullOr` wrappers disappear. Force either way with `AS "col!"` or `AS "col?"`.

## 5. New since 0.1

- Schema from migrations (`migrations = "./migrations"`), in Postgres or PGlite, and `effql check` for CI
- Offline mode: `effql prepare` writes `.effql/`, then `generate --offline` needs no database
- TLS (`sslmode`, `sslrootcert`, client certificates)
- Extension, composite, range and other types mapped to what `@effect/sql-pg` returns
- Branded keys and domains, typed constraint errors
- `@name?`, `IN (@ids[])`, `:nonEmpty`, `:execrows`, per-column overrides, `layout = "per-file"`
- `--check-plans` and `--watch`
