import { NodeRuntime } from "@effect/platform-node";
import { Effect, Layer } from "effect";
import { MigrationsLive } from "./migrations.ts";

// `pnpm run db:migrate`: apply pending migrations from ./migrations and exit.
Layer.build(MigrationsLive).pipe(
  Effect.scoped,
  Effect.tap(() => Effect.log("migrations are up to date")),
  NodeRuntime.runMain,
);
