import { Hono } from "hono";

import type { Context } from "../routers/_app";
import type { QueuedashAuthOptions } from "./auth";
import {
  createQueuedashFetchHandler,
  type QueuedashHtmlOptions,
} from "./utils";

export const createHonoAdapter = ({
  baseUrl,
  ctx,
  auth,
  assetBaseUrl,
}: {
  baseUrl: string;
  ctx: Context;
  auth?: QueuedashAuthOptions;
  assetBaseUrl?: QueuedashHtmlOptions["assetBaseUrl"];
}) => {
  const handle = createQueuedashFetchHandler({
    auth,
    baseUrl,
    ctx,
    assetBaseUrl,
  });

  return new Hono().all("*", (c) => handle(c.req.raw));
};
