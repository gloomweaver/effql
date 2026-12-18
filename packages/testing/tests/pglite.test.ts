import * as Effect from "effect/Effect";
import { describe, expect, test } from "vite-plus/test";
import { TestDatabase } from "../src/index.ts";
import { countUsers, insertUser, migrations } from "./fixtures.ts";

const run = <A, E>(effect: Effect.Effect<A, E, never>) => Effect.runPromise(effect);

describe("TestDatabase.layerPglite", () => {
  test("runs migrations and provides a working SqlClient", async () => {
    const count = await run(
      Effect.gen(function* () {
        yield* insertUser("a@example.com");
        yield* insertUser("b@example.com");
        return yield* countUsers;
      }).pipe(Effect.provide(TestDatabase.layerPglite({ migrations }))),
    );
    expect(count).toBe(2);
  });

  test("each build of the Layer starts from a clean database", async () => {
    const layer = TestDatabase.layerPglite({ migrations });
    await run(insertUser("a@example.com").pipe(Effect.provide(layer)));
    const count = await run(countUsers.pipe(Effect.provide(layer)));
    expect(count).toBe(0);
  });

  test("seed runs after migrations, truncateAll empties tables but keeps migrations", async () => {
    const [seeded, afterTruncate, nextId] = await run(
      Effect.gen(function* () {
        const seeded = yield* countUsers;
        yield* TestDatabase.truncateAll();
        const afterTruncate = yield* countUsers;
        const nextId = yield* insertUser("c@example.com");
        return [seeded, afterTruncate, nextId] as const;
      }).pipe(
        Effect.provide(
          TestDatabase.layerPglite({ migrations, seed: insertUser("seed@example.com") }),
        ),
      ),
    );
    expect(seeded).toBe(1);
    expect(afterTruncate).toBe(0);
    expect(nextId).toBe(1);
  });
});
