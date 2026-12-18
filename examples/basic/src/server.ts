import { NodeHttpServer, NodeRuntime } from "@effect/platform-node";
import { Layer } from "effect";
import { HttpRouter } from "effect/http";
import { createServer } from "node:http";
import { UsersApiLive } from "./httpApi.ts";

const port = Number(process.env.PORT ?? 3000);

const ServerLive = HttpRouter.serve(UsersApiLive).pipe(
  Layer.provide(NodeHttpServer.layer(createServer, { port })),
);

Layer.launch(ServerLive).pipe(NodeRuntime.runMain);
