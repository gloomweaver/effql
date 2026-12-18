# @effql/cli

[![npm: @effql/cli](https://img.shields.io/npm/v/%40effql%2Fcli?label=%40effql%2Fcli)](https://www.npmjs.com/package/@effql/cli)

The `effql` command: `sqlc`-style TypeScript code generation for Effect 4 SQL.

This package is a small launcher. The generator itself is a native Rust binary that npm installs from the matching platform package (`@effql/cli-darwin-arm64`, `-darwin-x64`, `-linux-arm64`, `-linux-x64` or `-win32-x64`). Set `EFFQL_BINARY` to use a binary from elsewhere.

## Install

```bash
npm install -D @effql/cli
pnpm add -D @effql/cli
```

Installing with `--omit=optional` / `--no-optional` skips the binary; reinstall without it.

## Usage

```bash
npx effql init       # writes effql.toml and sql/queries.sql
npx effql generate   # writes generated/index.ts
npx effql check      # fails if the generated module is out of date
npx effql prepare    # writes the offline query cache (.effql/)
npx effql --help
```

To build the schema from migrations without a Postgres server, also install the optional peers `@electric-sql/pglite` and `@electric-sql/pglite-socket`; the launcher runs them in Node for the native binary.

See the [main README](https://github.com/gloomweaver/effql#readme) for config and the end-to-end example.
