import { PgClient } from "@effect/sql-pg";
import { Effect, Layer, Redacted, Schema } from "effect";
import {
  HttpApi,
  HttpApiBuilder,
  HttpApiEndpoint,
  HttpApiGroup,
  HttpApiSchema,
} from "effect/http-api";
import { SqlClient } from "effect/sql";
import { randomUUID } from "node:crypto";
import {
  CreateUserResultSchema,
  GetUserResultSchema,
  ListUsersResultSchema,
  createUser,
  deleteUser,
  getUser,
  listUsers,
  updateUser,
} from "../generated/index.ts";

const UserIdParams = {
  id: Schema.String.check(Schema.isGUID()),
};

const CreateUserPayloadSchema = Schema.Struct({
  email: Schema.String,
});

const UpdateUserPayloadSchema = Schema.Struct({
  email: Schema.String,
});

export class UsersApi extends HttpApi.make("effql-example").add(
  HttpApiGroup.make("users").add(
    HttpApiEndpoint.post("createUser", "/users", {
      payload: CreateUserPayloadSchema,
      success: CreateUserResultSchema,
    }),
    HttpApiEndpoint.get("listUsers", "/users", {
      success: Schema.Array(ListUsersResultSchema),
    }),
    HttpApiEndpoint.get("getUser", "/users/:id", {
      params: UserIdParams,
      success: GetUserResultSchema,
    }),
    HttpApiEndpoint.put("updateUser", "/users/:id", {
      params: UserIdParams,
      payload: UpdateUserPayloadSchema,
      success: GetUserResultSchema,
    }),
    HttpApiEndpoint.delete("deleteUser", "/users/:id", {
      params: UserIdParams,
      success: HttpApiSchema.NoContent,
    }),
  ),
) {}

// Generated queries require `SqlClient`. Capture it once when the handlers are
// built, so every request reuses the same connection pool.
const UsersHandlers = HttpApiBuilder.group(
  UsersApi,
  "users",
  Effect.fn(function* (handlers) {
    const sql = yield* SqlClient.SqlClient;
    const run = <A, E>(effect: Effect.Effect<A, E, SqlClient.SqlClient>) =>
      effect.pipe(Effect.provideService(SqlClient.SqlClient, sql), Effect.orDie);

    return handlers.handleAll({
      createUser: ({ payload }) =>
        run(
          Effect.flatMap(Effect.sync(randomUUID), (id) => createUser({ id, email: payload.email })),
        ),
      listUsers: () => run(listUsers({})),
      getUser: ({ params: { id } }) => run(getUser({ id })),
      updateUser: ({ params: { id }, payload }) => run(updateUser({ id, email: payload.email })),
      deleteUser: ({ params: { id } }) => run(deleteUser({ id })),
    });
  }),
);

export const DatabaseLive = PgClient.layer({
  url: Redacted.make(
    process.env.DATABASE_URL ?? "postgres://postgres:postgres@127.0.0.1:54329/postgres",
  ),
});

export const UsersApiLive = HttpApiBuilder.layer(UsersApi).pipe(
  Layer.provide(UsersHandlers),
  Layer.provide(DatabaseLive),
);
