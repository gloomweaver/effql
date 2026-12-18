import * as Effect from "effect/Effect";
import * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";

const runSql = (text: string) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql.unsafe(text).unprepared;
  });

export const migrations = Migrator.fromRecord({
  "1_users": runSql(`
    CREATE TABLE users (
      id serial PRIMARY KEY,
      email text NOT NULL UNIQUE
    );
  `),
  "2_posts": runSql(`
    CREATE TABLE posts (
      id serial PRIMARY KEY,
      user_id integer NOT NULL REFERENCES users (id),
      title text NOT NULL
    );
  `),
});

export const insertUser = (email: string) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const rows = yield* sql<{ readonly id: number }>`
      INSERT INTO users (email) VALUES (${email}) RETURNING id
    `;
    return rows[0]!.id;
  });

export const countUsers = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const rows = yield* sql<{ readonly n: number }>`SELECT count(*)::int AS n FROM users`;
  return rows[0]!.n;
});
