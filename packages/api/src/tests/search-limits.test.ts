import { expect, it, vi } from "vitest";

import type { AdaptedJob } from "../queue-adapters/base.adapter";
import type { BullMQAdapter } from "../queue-adapters/bullmq.adapter";
import { appRouter } from "../routers/_app";
import { type Context, transformContext } from "../trpc";

const job = (id: string): AdaptedJob => ({
  id,
  name: "send",
  data: { recipient: "alice" },
  opts: {},
  createdAt: new Date(),
  processedAt: null,
  finishedAt: null,
  retriedAt: null,
  attemptsMade: 0,
});

const fixture = async (count = 1) => {
  const ctx = {
    queues: Array.from({ length: count }, (_, i) => ({
      type: "bullmq",
      displayName: String(i),
      queue: { name: String(i) },
    })),
    search: { maxScanned: 25 },
  } as unknown as Context;
  const { queues } = await transformContext(ctx);
  return {
    caller: appRouter.createCaller(ctx).job,
    adapters: queues.map(({ adapter }) => adapter as BullMQAdapter),
  };
};

it("shares the global scan budget while looking up exact IDs in every queue", async () => {
  const { caller, adapters } = await fixture(26);
  adapters.forEach((adapter, index) => {
    vi.spyOn(adapter, "getJob").mockResolvedValue(
      index === 25 ? job("exact") : null,
    );
    vi.spyOn(adapter, "getJobStatus").mockResolvedValue("failed");
    vi.spyOn(adapter, "getJobs").mockImplementation(async (_, start, end) =>
      Array.from({ length: end - start + 1 }, (_, i) => job(String(start + i))),
    );
  });
  const result = await caller.find({ query: "exact" });
  expect(result.scanned).toBe(25);
  expect(result.partial).toBe(true);
  expect(result.results[0]?.queueName).toBe("25");
});

it("does not match internal field labels or remove payload-only matches when data search is off", async () => {
  const {
    caller,
    adapters: [adapter],
  } = await fixture();
  vi.spyOn(adapter, "getJobs").mockResolvedValue([job("one")]);
  const remove = vi.spyOn(adapter, "removeJob").mockResolvedValue(undefined);
  const filter = { queueName: "0", status: "failed" as const, limit: 10 };
  expect((await caller.list({ ...filter, query: "name" })).jobs).toEqual([]);
  expect(
    (await caller.list({ ...filter, query: '"recipient":"alice"' })).jobs,
  ).toHaveLength(1);
  await caller.bulkRemoveByFilter({
    ...filter,
    query: "alice",
    searchInData: false,
  });
  expect(remove).not.toHaveBeenCalled();
});

it("uses the same due time for filtering and display", async () => {
  const {
    caller,
    adapters: [adapter],
  } = await fixture();
  vi.spyOn(adapter, "getJobs").mockResolvedValue([job("one")]);
  const due = new Date();
  const times = vi
    .spyOn(adapter, "getRunAts")
    .mockResolvedValue(new Map([["one", due]]));
  const result = await caller.list({
    queueName: "0",
    status: "delayed",
    limit: 10,
    from: due.getTime(),
  });
  expect(result.jobs[0]?.runAt).toEqual(due);
  expect(times).toHaveBeenCalledTimes(1);
});

it("limits an error group action to the failures shown", async () => {
  const {
    caller,
    adapters: [adapter],
  } = await fixture();
  const failure = (id: string, at: number) => ({
    ...job(id),
    finishedAt: new Date(at),
    failedReason: "Offline",
  });
  const now = Date.now();
  const jobs = [failure("current", now), failure("old", now - 7_200_000)];
  vi.spyOn(adapter, "getJobs").mockResolvedValue(jobs);
  vi.spyOn(adapter, "getFinishedRange").mockResolvedValue(null);
  const remove = vi.spyOn(adapter, "removeJob").mockResolvedValue(undefined);
  const {
    groups: [group],
  } = await caller.errorGroups({ queueName: "0", range: "1h" });
  jobs.unshift(failure("later", now + 1000));
  await caller.bulkRemoveByFilter({
    queueName: "0",
    status: "failed",
    error: group.fingerprint,
    from: group.firstSeen,
    to: group.lastSeen,
  });
  expect(remove.mock.calls).toEqual([["current"]]);
});
