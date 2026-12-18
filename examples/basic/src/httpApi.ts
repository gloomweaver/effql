import { PgClient } from "@effect/sql-pg";
import { Effect, Layer, Redacted, Schema } from "effect";
import {
  HttpApi,
  HttpApiBuilder,
  HttpApiEndpoint,
  HttpApiError,
  HttpApiGroup,
  HttpApiSchema,
} from "effect/http-api";
import { SqlClient } from "effect/sql";
import { randomUUID } from "node:crypto";
import {
  CreateUserResultSchema,
  GetUserResultSchema,
  ListUsersResultSchema,
  UserId,
  UsersEmailKeyViolation,
  createUser,
  deleteUser,
  getUser,
  listUsers,
  updateUser,
} from "../generated/index.ts";

// The generated brand: a path id decodes straight into a UserId.
const UserIdParams = {
  id: UserId,
};

const newUserId = Effect.sync(() => Schema.decodeSync(UserId)(randomUUID()));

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
      error: HttpApiError.Conflict,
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
      error: HttpApiError.Conflict,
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
    // users.email is UNIQUE: with constraint_errors the generated query fails
    // with a typed UsersEmailKeyViolation, which becomes a 409. Any other
    // failure is a defect.
    const conflictOnTakenEmail = <A, E>(effect: Effect.Effect<A, E, SqlClient.SqlClient>) =>
      effect.pipe(
        Effect.provideService(SqlClient.SqlClient, sql),
        Effect.catch((error) =>
          error instanceof UsersEmailKeyViolation
            ? Effect.fail(new HttpApiError.Conflict())
            : Effect.die(error),
        ),
      );

    return handlers.handleAll({
      createUser: ({ payload }) =>
        conflictOnTakenEmail(
          Effect.flatMap(newUserId, (id) => createUser({ id, email: payload.email })),
        ),
      listUsers: () => run(listUsers({})),
      getUser: ({ params: { id } }) => run(getUser({ id })),
      updateUser: ({ params: { id }, payload }) =>
        conflictOnTakenEmail(updateUser({ id, email: payload.email })),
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
