import { clsx } from "clsx";
import { LockKeyhole, Search, Star } from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useParams, useSearchParams } from "react-router";

import { Button } from "../components/Button";
import { ErrorCard } from "../components/ErrorCard";
import {
  type ErrorRange,
  type ErrorSort,
  ErrorGroups,
  formatErrorLabel,
  isErrorFingerprint,
  isErrorRange,
} from "../components/ErrorGroups";
import { GroupsSection } from "../components/GroupsSection";
import { HealthStrip } from "../components/HealthStrip";
import { JobSearch } from "../components/JobSearch";
import { JobTable } from "../components/JobTable";
import {
  formatJobTypeName,
  isJobTypeRange,
  type JobType,
  type JobTypeRange,
  JobTypes,
} from "../components/JobTypes";
import { Layout } from "../components/Layout";
import {
  canToggleQueueRunning,
  QueueActionMenu,
} from "../components/QueueActionMenu";
import { useQueuedash } from "../components/QueuedashProvider";
import { QueueStatusFilter } from "../components/QueueStatusFilter";
import { type QueueView, QueueViewTabs } from "../components/QueueViewTabs";
import { SchedulerTable } from "../components/SchedulerTable";
import { Skeleton } from "../components/Skeleton";
import { isWaitingOnWorkers, WorkersInline } from "../components/WorkersPanel";
import { NUM_OF_RETRIES } from "../utils/config";
import {
  type DateRange,
  hasDateRange,
  readDateRange,
  toDateRangeInput,
  writeDateRange,
} from "../utils/dateRange";
import { formatCount } from "../utils/format";
import {
  CARD_BORDER,
  FOCUS_RING,
  SECTION_LABEL,
  TEXT_MUTED,
} from "../utils/styles";
import type { Status } from "../utils/trpc";
import { trpc } from "../utils/trpc";
import {
  flattenUniqueJobs,
  getJobListRefetchInterval,
  isServerScannedJobList,
  isShortcutExemptTarget,
  type JobSort,
  shouldWriteEffectiveStatus,
  updateJobQueryParams,
  updateJobSortParams,
} from "../utils/viewState";

const VALID_STATUSES: Status[] = [
  "completed",
  "failed",
  "active",
  "prioritized",
  "waiting",
  "waiting-children",
  "delayed",
  "paused",
];

const isValidStatus = (value: string | null | undefined): value is Status =>
  !!value && VALID_STATUSES.includes(value as Status);

const ADAPTER_LABELS: Record<string, string> = {
  bull: "Bull",
  bullmq: "BullMQ",
  groupmq: "GroupMQ",
  bee: "Bee-Queue",
};

/** Memory pressure only becomes news near the ceiling; below that it is trivia. */
const memoryToneClass = (percentage: number): string => {
  if (percentage > 90) return "text-red-700 dark:text-red-400";
  if (percentage >= 75) return "text-amber-700 dark:text-amber-400";
  return TEXT_MUTED;
};

export const QueuePage = () => {
  const { portalContainer, preferences, setLastJobStatus, togglePinnedQueue } =
    useQueuedash();
  const { id } = useParams();
  const queueName = id as string;

  const [searchParams, setSearchParams] = useSearchParams();
  // The URL as last written or committed. The router applies a navigation in
  // a transition, so for a moment after a write the rendered params still
  // hold the old URL, and a write built on them undid the one before it: a
  // retry that landed just after `j` closed the job `j` had moved to.
  const latestParamsRef = useRef(searchParams);
  useLayoutEffect(() => {
    latestParamsRef.current = searchParams;
  }, [searchParams]);

  const requestedView = searchParams.get("view");
  const requestedSchedulersView = requestedView === "schedulers";
  const isErrorsView = requestedView === "errors";
  const requestedTypesView = requestedView === "types";
  // An error group from the Errors tab, as a filter on the Jobs view.
  const rawErrorFilter = searchParams.get("error");
  const errorFingerprint = isErrorFingerprint(rawErrorFilter)
    ? rawErrorFilter
    : null;
  const rawErrorRange = searchParams.get("range");
  const errorRange: ErrorRange = isErrorRange(rawErrorRange)
    ? rawErrorRange
    : "24h";
  const errorSort: ErrorSort =
    searchParams.get("errorSort") === "recent" ? "recent" : "count";
  const typeRange: JobTypeRange = isJobTypeRange(rawErrorRange)
    ? rawErrorRange
    : "24h";
  const rawQuery = searchParams.get("q")?.trim() ?? "";
  const query = rawQuery.slice(0, 200);
  const requestedSort = searchParams.get("sort");
  const sort: JobSort =
    requestedSort === "newest" || requestedSort === "oldest"
      ? requestedSort
      : "queue";
  // A job name from the Job types tab.
  const jobName = searchParams.get("name")?.slice(0, 200) || null;
  // Presets as offsets (`from=now-1h`), custom ranges as moments.
  const rawFrom = searchParams.get("from");
  const rawTo = searchParams.get("to");
  const dateRange = useMemo(
    () => readDateRange(rawFrom, rawTo),
    [rawFrom, rawTo],
  );
  // Every other filter lives in the URL; a group kept in component state made
  // a filtered view unshareable and silently dropped it on reload while the
  // destructive buttons still said "Remove matches".
  const selectedGroupId = searchParams.get("group") || null;
  const selectedJobId = searchParams.get("job");
  const preferredStatus =
    preferences.defaultJobStatus === "remember"
      ? preferences.lastJobStatus
      : preferences.defaultJobStatus;

  const updateParams = useCallback(
    (
      update: (next: URLSearchParams) => URLSearchParams | void,
      options?: { replace?: boolean },
    ) => {
      const current = new URLSearchParams(latestParamsRef.current);
      const next = update(current) ?? current;
      latestParamsRef.current = next;
      setSearchParams(next, options);
    },
    [setSearchParams],
  );

  useEffect(() => {
    if (rawQuery.length <= 200) return;
    updateParams((next) => next.set("q", query), { replace: true });
  }, [query, rawQuery.length, updateParams]);

  const handleStatusChange = useCallback(
    (next: Status) => {
      setLastJobStatus(next);
      updateParams((params) => {
        params.set("status", next);
        params.delete("view");
        params.delete("job");
      });
    },
    [setLastJobStatus, updateParams],
  );

  const handleViewChange = useCallback(
    (view: QueueView) => {
      updateParams((params) => {
        if (view === "jobs") {
          params.delete("view");
        } else {
          params.set("view", view);
          params.delete("status");
        }
        params.delete("job");
      });
    },
    [updateParams],
  );

  const handleSelectGroup = useCallback(
    (groupId: string | null) => {
      updateParams((next) => {
        if (groupId) next.set("group", groupId);
        else next.delete("group");
        next.delete("job");
      });
    },
    [updateParams],
  );

  const handleClearFilters = useCallback(() => {
    updateParams((next) => {
      next.delete("q");
      next.delete("group");
      next.delete("error");
      next.delete("name");
      writeDateRange(next, {});
    });
  }, [updateParams]);

  // Opening pushes so Back closes the panel instead of leaving the queue;
  // closing and stepping replace so triaging twenty failures doesn't bury the
  // queue twenty entries deep.
  const handleSelectJob = useCallback(
    (jobId: string | null) => {
      updateParams(
        (next) => {
          if (jobId) next.set("job", jobId);
          else next.delete("job");
        },
        { replace: jobId === null },
      );
    },
    [updateParams],
  );

  // For an action that settles after the reader may have moved on, so it only
  // ever closes the job it ran on.
  const handleJobLeft = useCallback(
    (jobId: string) => {
      if (latestParamsRef.current.get("job") !== jobId) return;
      handleSelectJob(null);
    },
    [handleSelectJob],
  );

  const queueReq = trpc.queue.byName.useQuery(
    {
      queueName,
    },
    {
      enabled: !!queueName,
      refetchInterval: preferences.refreshIntervalMs,
      retry: NUM_OF_RETRIES,
    },
  );
  const isSchedulersView =
    requestedSchedulersView && queueReq.data?.supports.schedulers !== false;
  const isTypesView =
    requestedTypesView && queueReq.data?.supports.jobNames !== false;
  // Views that aren't a job list: no status, no search, no list query.
  const isOtherView = isSchedulersView || isErrorsView || isTypesView;

  // Derived on every render - the URL, then the preference, then what the
  // queue supports - rather than held in state and corrected by an effect.
  // This page is not remounted between queues, so the state carried one
  // queue's status into the next and asked the new queue for it first.
  const requestedStatus = searchParams.get("status");
  const candidateStatus = isValidStatus(requestedStatus)
    ? requestedStatus
    : preferredStatus;
  const supportedStatuses = queueReq.data?.supports.statuses;
  const status = (
    supportedStatuses && !supportedStatuses.includes(candidateStatus)
      ? supportedStatuses.includes("completed")
        ? "completed"
        : (supportedStatuses[0] ?? candidateStatus)
      : candidateStatus
  ) as Status;
  // A filtered, grouped or sorted list is rebuilt by a server-side scan on
  // every request, so it polls on a slower floor than a range read. A date
  // range is a range read only for the finished jobs BullMQ and Bull keep
  // sorted by finish time.
  const isServerScanned = isServerScannedJobList({
    error: errorFingerprint,
    groupId: selectedGroupId,
    name: jobName,
    query,
    scansRange:
      hasDateRange(dateRange) &&
      !(
        (status === "completed" || status === "failed") &&
        (queueReq.data?.type === "bullmq" || queueReq.data?.type === "bull")
      ),
    sort,
  });

  const jobListInput = {
    queueName,
    limit: preferences.jobsPerPage,
    status,
    groupId: selectedGroupId ?? undefined,
    query: query || undefined,
    error: errorFingerprint ?? undefined,
    name: jobName ?? undefined,
    ...toDateRangeInput(dateRange),
    sort,
  };

  const {
    data,
    fetchNextPage,
    isLoading,
    isError,
    isFetchingNextPage,
    isRefetching,
    hasNextPage,
    refetch,
  } = trpc.job.list.useInfiniteQuery(jobListInput, {
    getNextPageParam: (lastPage) => lastPage.nextCursor,
    enabled:
      !!queueName &&
      !isOtherView &&
      !!queueReq.data &&
      queueReq.data.supports.statuses.includes(status),
    refetchInterval: (queryState) =>
      getJobListRefetchInterval(
        (queryState.state.data as { pages?: readonly unknown[] } | undefined)
          ?.pages?.length ?? 0,
        preferences.refreshIntervalMs,
        isServerScanned,
      ),
    retry: NUM_OF_RETRIES,
  });

  // Only the URL is left to an effect: once the queue says what it supports,
  // the status shown is written back, so the link reproduces the view.
  useEffect(() => {
    if (
      supportedStatuses &&
      shouldWriteEffectiveStatus({
        effectiveStatus: status,
        isSchedulersView: isOtherView,
        params: searchParams,
      })
    ) {
      updateParams((next) => next.set("status", status), { replace: true });
    }
  }, [isOtherView, searchParams, status, supportedStatuses, updateParams]);

  useEffect(() => {
    if (
      !requestedSchedulersView ||
      !queueReq.data ||
      queueReq.data.supports.schedulers
    ) {
      return;
    }

    updateParams((next) => next.delete("view"), { replace: true });
  }, [queueReq.data, requestedSchedulersView, updateParams]);

  useEffect(() => {
    if (requestedTypesView && queueReq.data?.supports.jobNames === false) {
      updateParams((next) => next.delete("view"), { replace: true });
    }
  }, [queueReq.data, requestedTypesView, updateParams]);

  // A type opens as its jobs over the same window: its failures, if it had
  // any, else its completions.
  const handleOpenType = (type: JobType) => {
    updateParams((next) => {
      next.delete("view");
      next.delete("range");
      next.delete("q");
      next.delete("group");
      next.delete("error");
      next.delete("job");
      next.set("name", type.name);
      next.set("status", type.failed > 0 ? "failed" : "completed");
      writeDateRange(next, {
        from: {
          offset: -{ "1h": 60, "24h": 1_440, "7d": 10_080 }[typeRange] * 60_000,
        },
      });
    });
  };

  useEffect(() => {
    if (queueReq.data && !queueReq.data.supports.groups && selectedGroupId) {
      updateParams((next) => next.delete("group"), { replace: true });
    }
  }, [queueReq.data, selectedGroupId, updateParams]);

  const schedulersReq = trpc.scheduler.list.useQuery(
    { queueName },
    {
      enabled: !!queueName && !!queueReq.data?.supports.schedulers,
      refetchInterval: preferences.refreshIntervalMs,
      retry: NUM_OF_RETRIES,
    },
  );

  // The Errors view runs this query; the tab only reads what it last found.
  const errorGroupsReq = trpc.job.errorGroups.useQuery(
    { queueName, range: errorRange },
    { enabled: false },
  );

  const jobs = flattenUniqueJobs(data?.pages);
  const totalJobs = data?.pages.at(-1)?.totalCount || 0;
  const firstPage = data?.pages[0];
  const searchMeta =
    firstPage && "searchMeta" in firstPage ? firstPage.searchMeta : undefined;
  const isJobListLoading = isLoading || queueReq.isPending;
  const loadedPageCount = data?.pages.length ?? 0;

  const utils = trpc.useUtils();
  const handleResetPages = () => {
    utils.job.list.setInfiniteData(jobListInput, (current) =>
      current && current.pages.length > 1
        ? {
            pages: current.pages.slice(0, 1),
            pageParams: current.pageParams.slice(0, 1),
          }
        : current,
    );
  };

  // The keyboard handler must read the live list without re-binding on every
  // poll, so it goes through a ref rather than the effect's dependencies.
  const jobsRef = useRef(jobs);
  useEffect(() => {
    jobsRef.current = jobs;
  });

  const stepSelectedJob = useCallback(
    (delta: number) => {
      // From the job last asked for rather than the one this render shows, so
      // a second `j` before the first has committed steps on instead of
      // repeating it.
      const currentId = latestParamsRef.current.get("job");
      if (!currentId) return;
      const currentJobs = jobsRef.current;
      const index = currentJobs.findIndex((job) => job.id === currentId);
      if (index < 0) return;
      const nextJob = currentJobs[index + delta];
      if (!nextJob) return;
      updateParams((next) => next.set("job", nextJob.id), { replace: true });
    },
    [updateParams],
  );

  // Bound to the document but gated on the target, because the root itself is
  // never focused: on a fresh load `activeElement` is `<body>`, an *ancestor*
  // of the root, so a listener on the root alone never fired and the shortcuts
  // were dead until you clicked inside. Still embeddable - a keystroke aimed at
  // anything outside the dashboard is ignored.
  useEffect(() => {
    const root = portalContainer;
    if (!root) return;
    const doc = root.ownerDocument;

    const handleKeyDown = (event: Event) => {
      const keyboardEvent = event as KeyboardEvent;
      if (
        keyboardEvent.defaultPrevented ||
        keyboardEvent.metaKey ||
        keyboardEvent.ctrlKey ||
        keyboardEvent.altKey
      ) {
        return;
      }

      const target = keyboardEvent.target as HTMLElement | null;
      // `body`/`html` mean "nothing in particular is focused" and belong to us;
      // any other node outside the root belongs to the host app.
      const isOurs =
        !target ||
        target === doc.body ||
        target === doc.documentElement ||
        root.contains(target);
      if (!isOurs) return;

      // A text field owns its keys, and an alert dialog, menu or listbox runs
      // its own keyboard model. `j` over the "Remove job?" confirmation used
      // to step the panel behind it, and Remove then deleted the next job.
      if (isShortcutExemptTarget(target)) return;

      if (keyboardEvent.key === "Escape") {
        if (selectedJobId) handleSelectJob(null);
        return;
      }

      // The open panel is a focus-trapped dialog, so pulling focus back to the
      // filter behind it would only be undone by the trap.
      if (keyboardEvent.key === "/" && !selectedJobId) {
        const input = root.querySelector<HTMLInputElement>(
          'input[aria-label="Filter jobs"]',
        );
        if (!input) return;
        keyboardEvent.preventDefault();
        input.focus();
        input.select();
        return;
      }

      if (!selectedJobId) return;

      if (keyboardEvent.key === "j") {
        keyboardEvent.preventDefault();
        stepSelectedJob(1);
        return;
      }

      if (keyboardEvent.key === "k") {
        keyboardEvent.preventDefault();
        stepSelectedJob(-1);
      }
    };

    doc.addEventListener("keydown", handleKeyDown);
    return () => doc.removeEventListener("keydown", handleKeyDown);
  }, [handleSelectJob, portalContainer, selectedJobId, stepSelectedJob]);

  // "Here's a job ID from a ticket, where is it?" - without this the only
  // answer is to guess the status and press Apply in all eight tabs.
  // It belongs to the queue, status and query it was asked for. A flag reset
  // by an effect was still set for the render after the query changed - long
  // enough to fire a search nobody asked for.
  const crossStatusSearchKey = JSON.stringify([queueName, status, query]);
  const [crossStatusSearchFor, setCrossStatusSearchFor] = useState<
    string | null
  >(null);
  const searchAllStatuses = crossStatusSearchFor === crossStatusSearchKey;

  const crossStatusSearch = trpc.job.search.useQuery(
    { queueName, query },
    {
      enabled: searchAllStatuses && !!query && !isSchedulersView,
      retry: NUM_OF_RETRIES,
    },
  );

  // Offered whenever a filter is active, not only when this status came up
  // empty: one incidental match in `completed` used to hide the only route to
  // the same job sitting in `failed`.
  const showCrossStatusSearch =
    !isOtherView && !isError && !isJobListLoading && !!query;
  const errorGroup =
    firstPage && "errorGroup" in firstPage ? firstPage.errorGroup : null;
  const hasMatchesInStatus = jobs.length > 0;

  // The query found the job across statuses, but kept, it would filter the
  // target status's bounded list - the list the job was missing from.
  const openJobInStatus = (jobId: string, jobStatus: Status) => {
    updateParams((next) => {
      next.set("status", jobStatus);
      next.delete("view");
      next.delete("group");
      next.delete("q");
      next.delete("name");
      writeDateRange(next, {});
      next.set("job", jobId);
    });
  };

  const handleDateRangeChange = (range: DateRange) => {
    updateParams((next) => {
      writeDateRange(next, range);
      next.set("status", status);
    });
  };

  const isPinned = preferences.pinnedQueues.includes(queueName);
  const client = queueReq.data?.client;
  const memoryPercentage = (client?.usedMemoryPercentage ?? 0) * 100;
  // What the queue runs on, as a subtitle: identity first (adapter, Redis
  // version), then clients and memory. This used to be a bar pinned to the
  // bottom of the viewport, which handed Redis memory trivia the most
  // permanent slot on the page.
  const connectionMeta =
    queueReq.data && client ? (
      // Each fact carries the "·" before it and never breaks inside, so a
      // narrow screen wraps before a dot rather than leaving one at a line end.
      <p
        className={clsx(
          "mt-1 flex flex-wrap items-center gap-x-1.5 font-mono text-[11px] tabular-nums max-sm:text-xs max-sm:leading-[18px]",
          TEXT_MUTED,
        )}
      >
        <span>{ADAPTER_LABELS[queueReq.data.type] ?? queueReq.data.type}</span>
        <span className="whitespace-nowrap">
          <span aria-hidden="true">· </span>Redis {client.version}
        </span>
        <span className="whitespace-nowrap">
          <span aria-hidden="true">· </span>
          {formatCount(client.connectedClients)} clients
        </span>
        {/* No blocked-clients count: INFO reports it for the whole server,
            and every idle worker blocks while it waits for a job, so healthy
            queues always have some. */}
        <span
          className={clsx(
            "whitespace-nowrap",
            memoryToneClass(memoryPercentage),
          )}
        >
          <span aria-hidden="true">· </span>
          {client.usedMemoryHuman} of {client.totalMemoryHuman} memory
        </span>
        {/* Queues with metrics show workers in the Health strip; the rest
            have no strip, so the count joins the other facts here. */}
        {queueReq.data.supports.workers === true &&
        !queueReq.data.supports.metrics ? (
          <span className="whitespace-nowrap">
            <span aria-hidden="true">· </span>
            <WorkersInline
              queue={queueReq.data}
              queueName={queueName}
              hasPendingWork={isWaitingOnWorkers(queueReq.data.counts)}
            />
          </span>
        ) : null}
      </p>
    ) : queueReq.data ? null : (
      <Skeleton className="mt-1.5 h-3.5 w-72 rounded" />
    );

  return (
    <Layout>
      {queueReq.isError ? (
        queueReq.error.data?.code === "NOT_FOUND" ? (
          <ErrorCard
            tone="empty"
            title="No queue found"
            message={`No queue named "${queueName}" is registered with this dashboard. Check the link, or pick a queue from the sidebar.`}
          />
        ) : (
          <ErrorCard
            title="Could not fetch queue"
            message={
              queueReq.error.message ||
              "The dashboard could not reach this queue's Redis connection."
            }
            onRetry={() => queueReq.refetch()}
            isRetrying={queueReq.isRefetching}
          />
        )
      ) : (
        <div className="space-y-5">
          <header className="flex flex-wrap items-start justify-between gap-x-4 gap-y-3 max-sm:flex-nowrap">
            <div className="min-w-0 max-sm:flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <h1 className="text-xl font-semibold tracking-tight text-gray-900 max-sm:text-[22px] max-sm:leading-7 dark:text-white">
                  {queueReq.data ? (
                    queueReq.data.displayName
                  ) : (
                    <Skeleton className="h-7 w-40 rounded" />
                  )}
                </h1>
                {queueReq.data ? (
                  <button
                    type="button"
                    onClick={() => togglePinnedQueue(queueName)}
                    aria-label={`${isPinned ? "Unpin" : "Pin"} ${queueReq.data.displayName}`}
                    title={`${isPinned ? "Unpin" : "Pin"} queue`}
                    className={clsx(
                      "flex size-7 items-center justify-center rounded-md text-gray-500 transition-colors duration-150 hover:bg-gray-100 hover:text-amber-500 active:bg-gray-200 dark:text-slate-400 dark:hover:bg-slate-800 dark:hover:text-amber-400 dark:active:bg-slate-700",
                      FOCUS_RING,
                    )}
                  >
                    <Star
                      className="size-3.5"
                      fill={isPinned ? "currentColor" : "none"}
                    />
                  </button>
                ) : null}
                {queueReq.data?.access.mode === "read-only" ? (
                  <span className="flex shrink-0 items-center gap-1 rounded-full bg-gray-100 px-2 py-px text-[10px] font-medium text-gray-600 dark:bg-slate-800 dark:text-slate-300">
                    <LockKeyhole className="size-2.5" />
                    Read-only
                  </span>
                ) : null}
                {/* Redundant beside the amber Resume button, so it is only
                    shown on mobile, where Resume folds into the menu, and to
                    viewers who cannot resume. */}
                {queueReq.data?.paused ? (
                  <span
                    className={clsx(
                      "shrink-0 rounded-full bg-amber-100 px-2 py-px text-[10px] font-medium text-amber-800 dark:bg-amber-950/40 dark:text-amber-400",
                      canToggleQueueRunning(queueReq.data) && "sm:hidden",
                    )}
                  >
                    Paused
                  </span>
                ) : null}
              </div>
              {connectionMeta}
            </div>
            {/* Actions sit at the far edge, where every other page puts them,
                instead of in the run of badges after the title. */}
            {queueReq.data ? (
              // A phone's 44px "…" sits in the corner, its padding hanging
              // past the title's line like the mockup's.
              <div className="shrink-0 max-sm:-mt-2 max-sm:-mr-2.5">
                <QueueActionMenu queue={queueReq.data} />
              </div>
            ) : null}
          </header>

          <HealthStrip
            key={queueName}
            queue={queueReq.data}
            queueName={queueName}
          />

          <div className="space-y-3">
            {queueReq.data ? (
              <QueueViewTabs
                view={
                  isSchedulersView
                    ? "schedulers"
                    : isErrorsView
                      ? "errors"
                      : isTypesView
                        ? "types"
                        : "jobs"
                }
                errorCount={errorGroupsReq.data?.groups.length}
                schedulerCount={schedulersReq.data?.length}
                showSchedulers={queueReq.data.supports.schedulers}
                showTypes={queueReq.data.supports.jobNames}
                onViewChange={handleViewChange}
              />
            ) : null}
            {!isOtherView ? (
              <QueueStatusFilter
                status={status}
                queue={queueReq.data}
                onStatusChange={handleStatusChange}
              />
            ) : null}
            {!isOtherView && queueReq.data?.supports.groups ? (
              <GroupsSection
                canRemoveJobs={queueReq.data.access.actions["job.remove"]}
                queueName={queueName}
                selectedGroupId={selectedGroupId}
                onSelectGroup={handleSelectGroup}
              />
            ) : null}
            {!isOtherView ? (
              <JobSearch
                status={status}
                query={query}
                sort={sort}
                dateRange={dateRange}
                isLoading={isJobListLoading}
                countInput={{
                  queueName,
                  status,
                  groupId: jobListInput.groupId,
                  query: jobListInput.query,
                  error: jobListInput.error,
                  name: jobListInput.name,
                }}
                onDateRangeChange={handleDateRangeChange}
                nameFilter={
                  jobName
                    ? {
                        label: formatJobTypeName(jobName),
                        onClear: () =>
                          updateParams((next) => {
                            next.delete("name");
                          }),
                      }
                    : undefined
                }
                errorFilter={
                  errorFingerprint
                    ? {
                        label: errorGroup
                          ? formatErrorLabel(errorGroup)
                          : "this error group",
                        onClear: () =>
                          updateParams((next) => {
                            next.delete("error");
                          }),
                      }
                    : undefined
                }
                onQueryChange={(nextQuery) => {
                  updateParams((current) =>
                    updateJobQueryParams(current, status, nextQuery),
                  );
                }}
                onSortChange={(nextSort) => {
                  updateParams((current) =>
                    updateJobSortParams(current, status, nextSort),
                  );
                }}
              />
            ) : null}
            {isTypesView ? (
              <JobTypes
                key={queueName}
                queueName={queueName}
                queue={queueReq.data}
                range={typeRange}
                onRangeChange={(nextRange) =>
                  updateParams(
                    (next) => {
                      if (nextRange === "24h") next.delete("range");
                      else next.set("range", nextRange);
                    },
                    { replace: true },
                  )
                }
                onOpenType={handleOpenType}
              />
            ) : isErrorsView ? (
              <ErrorGroups
                // Remounted per queue, like HealthStrip: the groups keep
                // their previous data across a range change, never across
                // queues.
                key={queueName}
                queueName={queueName}
                queue={queueReq.data}
                range={errorRange}
                sort={errorSort}
                onRangeChange={(nextRange) =>
                  updateParams(
                    (next) => {
                      if (nextRange === "24h") next.delete("range");
                      else next.set("range", nextRange);
                    },
                    { replace: true },
                  )
                }
                onSortChange={(nextSort) =>
                  updateParams(
                    (next) => {
                      if (nextSort === "count") next.delete("errorSort");
                      else next.set("errorSort", nextSort);
                    },
                    { replace: true },
                  )
                }
                onOpenGroup={(group) =>
                  updateParams((next) => {
                    next.delete("view");
                    next.delete("range");
                    next.delete("errorSort");
                    next.delete("q");
                    next.delete("group");
                    next.delete("job");
                    next.set("status", "failed");
                    next.delete("name");
                    writeDateRange(next, {
                      from: { at: group.firstSeen },
                      to: { at: group.lastSeen },
                    });
                    next.set("error", group.fingerprint);
                  })
                }
              />
            ) : isSchedulersView ? (
              <SchedulerTable
                canRemove={
                  queueReq.data?.access.actions["scheduler.remove"] === true
                }
                queue={queueReq.data}
                queueName={queueName}
              />
            ) : isError ? (
              <ErrorCard
                title="Could not fetch jobs"
                message={`The ${status} list could not be read. The queue itself is still reachable.`}
                onRetry={() => refetch()}
                isRetrying={isRefetching}
              />
            ) : (
              <div className="space-y-3">
                <JobTable
                  onBottomInView={() => {
                    if (isFetchingNextPage || !hasNextPage) return;
                    fetchNextPage();
                  }}
                  status={status}
                  totalJobs={totalJobs}
                  jobs={jobs.map((j) => ({ ...j, status }))}
                  isLoading={isJobListLoading}
                  isFetchingNextPage={isFetchingNextPage}
                  queueName={queueName}
                  queue={queueReq.data}
                  selectedGroupId={selectedGroupId}
                  errorFingerprint={errorFingerprint}
                  jobName={jobName}
                  dateRange={dateRange}
                  sort={sort}
                  selectedJobId={selectedJobId}
                  onSelectJob={handleSelectJob}
                  onJobLeft={handleJobLeft}
                  onStepJob={stepSelectedJob}
                  onClearFilters={handleClearFilters}
                  loadedPageCount={loadedPageCount}
                  onResetPages={handleResetPages}
                  query={query || undefined}
                  scannedCount={searchMeta?.scanned}
                  searchIsPartial={searchMeta?.capped === true}
                />
                {showCrossStatusSearch ? (
                  <div className={clsx("rounded-xl p-4", CARD_BORDER)}>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <p className={SECTION_LABEL}>
                        {hasMatchesInStatus
                          ? "Other statuses"
                          : `Not in ${status}`}
                      </p>
                      {searchAllStatuses ? null : (
                        <Button
                          size="sm"
                          label="Search all statuses"
                          icon={<Search className="size-3.5" />}
                          onClick={() =>
                            setCrossStatusSearchFor(crossStatusSearchKey)
                          }
                        />
                      )}
                    </div>
                    {searchAllStatuses ? (
                      crossStatusSearch.isPending ? (
                        <div className="mt-3 space-y-2">
                          <Skeleton className="h-8 w-full rounded-lg" />
                          <Skeleton className="h-8 w-full rounded-lg" />
                        </div>
                      ) : crossStatusSearch.isError ? (
                        <ErrorCard
                          className="mt-3"
                          title="Could not search all statuses"
                          message={crossStatusSearch.error.message}
                          onRetry={() => crossStatusSearch.refetch()}
                          isRetrying={crossStatusSearch.isRefetching}
                        />
                      ) : crossStatusSearch.data.results.length === 0 ? (
                        <p className={clsx("mt-2 text-sm", TEXT_MUTED)}>
                          No job matching “{query}” in any status.
                        </p>
                      ) : (
                        <ul className="mt-3 space-y-1">
                          {crossStatusSearch.data.results.map(
                            ({ job, status: jobStatus }) => (
                              <li key={`${jobStatus ?? "unknown"}-${job.id}`}>
                                <button
                                  type="button"
                                  disabled={!isValidStatus(jobStatus)}
                                  onClick={() => {
                                    if (!isValidStatus(jobStatus)) return;
                                    openJobInStatus(job.id, jobStatus);
                                  }}
                                  className={clsx(
                                    "flex w-full items-center justify-between gap-3 rounded-lg px-2.5 py-1.5 text-left transition-colors duration-150 enabled:hover:bg-gray-50 enabled:active:bg-gray-100 disabled:opacity-60 dark:enabled:hover:bg-slate-800/60 dark:enabled:active:bg-slate-800",
                                    FOCUS_RING,
                                  )}
                                >
                                  <span className="truncate font-mono text-sm text-gray-900 dark:text-white">
                                    {job.name?.trim() || job.id}
                                  </span>
                                  <span
                                    className={clsx(
                                      "shrink-0 rounded-full bg-gray-100 px-2 py-px text-[10px] font-medium dark:bg-slate-800",
                                      TEXT_MUTED,
                                    )}
                                  >
                                    {jobStatus ?? "unknown"}
                                  </span>
                                </button>
                              </li>
                            ),
                          )}
                        </ul>
                      )
                    ) : (
                      <p className={clsx("mt-2 text-sm", TEXT_MUTED)}>
                        {hasMatchesInStatus
                          ? `This list only covers ${status}. Other jobs matching “${query}” may be sitting in another status.`
                          : `Nothing in ${status} matches “${query}”. It may be sitting in another status.`}
                      </p>
                    )}
                  </div>
                ) : null}
              </div>
            )}
          </div>
        </div>
      )}
    </Layout>
  );
};
