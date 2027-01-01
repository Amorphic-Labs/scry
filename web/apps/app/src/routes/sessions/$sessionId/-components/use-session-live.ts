import { getGetSessionQueryKey, getTurnCostsQueryKey } from "@scry/api/endpoints/sessions/sessions";
import { LiveEvent } from "@scry/api/model";
import type { SessionChangeOutput } from "@scry/api/model";
import { hashKey, useQuery, useQueryClient } from "@tanstack/react-query";
import type { QueryKey } from "@tanstack/react-query";
import { useEffect, useRef } from "react";
import type { LiveFeed, OpenLiveFeed } from "#/lib/live-feed";
import {
  HEADER_PARAMS,
  changedMessagesOptions,
  expandedTranscriptFrom,
  messagesOptions,
  timelineOptions,
} from "./session-queries";
import type { ChangedMessagesQuery } from "./session-queries";

/**
 * The queries a change to the facts of a session of the tree makes stale: the facts, which hold
 * the tree, and the turn costs, which share out the tree's usage that its sessions' settles store.
 */
function factsKeys(sessionId: string): QueryKey[] {
  return [getGetSessionQueryKey(sessionId, HEADER_PARAMS), getTurnCostsQueryKey(sessionId)];
}

/**
 * The queries of `sessionId`'s page that `change` makes stale; none for its transcript, which
 * reads on from the change's `from`.
 */
function changedKeys(sessionId: string, change: SessionChangeOutput): QueryKey[] {
  // The page shows only the facts of the tree's other sessions.
  if (change.session_id !== sessionId) return change.part === "facts" ? factsKeys(sessionId) : [];
  switch (change.part) {
    case "facts":
      return factsKeys(sessionId);
    case "steps":
      return [timelineOptions(sessionId).queryKey];
    case "costs":
      return [getTurnCostsQueryKey(sessionId)];
    case "transcript":
      return [];
    default: {
      const unknown: never = change;
      throw new Error(`cannot read session change ${JSON.stringify(unknown)}`);
    }
  }
}

/** The earlier in thread order of the place `asked` before, if any, and `from`. */
function earliest(asked: string | null, from: string): string {
  return asked !== null && asked < from ? asked : from;
}

/** The reads the live feed asked for that haven't started, and whether a batch of reads runs. */
interface PendingReads {
  /** The queries to read again, by their keys' hashes. */
  readonly keys: Map<string, QueryKey>;
  /** Where the transcript reads on from, the earliest place asked for; null when none was. */
  transcriptFrom: string | null;
  /**
   * Where the transcript reads on from once the list's own read ends: that read was under way
   * when the transcript's was asked, and may have started before the change; null when none waits.
   */
  afterListFrom: string | null;
  /** After pagination, check the expanded first page or just read after the last message. */
  catchUp: "expanded" | "suffix" | null;
  /** Whether a batch of reads is under way. */
  isReading: boolean;
}

/**
 * The read of `sessionId`'s changed messages from the place `from()` names, run only by a refetch.
 * `from` reads a ref, so it goes to a Hook: React Compiler takes a ref-reading function passed to a
 * plain function, such as the options builder, for a read during render.
 */
function useChangedMessages(sessionId: string, from: () => string | null): ChangedMessagesQuery {
  return useQuery({ ...changedMessagesOptions(sessionId, from), enabled: false });
}

/** What `useSessionLive` follows. */
interface SessionLiveOptions {
  readonly sessionId: string;
  /** The root of the session's tree, which its facts name; null until they load. */
  readonly treeId: string | null;
  /** Restart a transcript page that was already in flight when the feed opened. */
  readonly fetchNextMessages: () => Promise<unknown>;
  readonly openFeed: OpenLiveFeed;
}

/**
 * Reads `sessionId`'s page again where the live feed says it changed, and never on a timer: the
 * facts and tree when a session of its tree stores facts, the timeline when its steps are stored,
 * the turn costs when its calls are priced, and the transcript from where a normalize pass wrote;
 * everything when the feed asks for a resync. The feed is open while the tab shows. Returns the
 * read of the changed messages, whose failure the conversation shows.
 */
export function useSessionLive({
  sessionId,
  treeId,
  fetchNextMessages,
  openFeed,
}: SessionLiveOptions): ChangedMessagesQuery {
  const queryClient = useQueryClient();
  // Where the read of the changed messages starts, which its retry reads from again; null before
  // the first.
  const changedFrom = useRef<string | null>(null);
  const changedMessages = useChangedMessages(sessionId, () => changedFrom.current);
  const refetchChangedMessages = changedMessages.refetch;
  // Both outlive a feed, so the next one, after a hidden tab or once the tree is known, resumes
  // where the last left off.
  const lastEventId = useRef<string | null>(null);
  const pending = useRef<PendingReads>({
    keys: new Map(),
    transcriptFrom: null,
    afterListFrom: null,
    catchUp: null,
    isReading: false,
  });

  useEffect(() => {
    const listKey = messagesOptions(sessionId).queryKey;
    const timelineKey = timelineOptions(sessionId).queryKey;
    const changedKey = changedMessagesOptions(sessionId, () => changedFrom.current).queryKey;

    const readChangedMessages = async (position: string) => {
      // A reconnect can queue before the previous read fails, so merge at the start of the read.
      const previous = queryClient.getQueryState(changedKey);
      const from =
        previous?.status === "error" ? earliest(changedFrom.current, position) : position;
      changedFrom.current = from;
      const { status, data } = await refetchChangedMessages();
      // A null answer wrote nothing: the list's own read was under way, and may predate the change.
      if (status === "success" && data === null) {
        pending.current.afterListFrom = earliest(pending.current.afterListFrom, from);
        // The list's read may have ended already, so nothing else would start this one.
        readAfterList();
      }
    };

    // With no cached data, invalidation alone joins the request that predates the subscription.
    const cancelFirstPage = (queryKey: QueryKey) => {
      const page = queryClient.getQueryState(queryKey);
      if (page?.fetchStatus !== "fetching" || page.data !== undefined) return;
      // Query aborts synchronously and absorbs the cancellation error.
      void queryClient.cancelQueries({ queryKey, exact: true });
    };

    // One batch of reads at a time: what the feed asks meanwhile merges into the next, which runs
    // when it ends. A hidden tab reads nothing until it shows again.
    const readBatches = async () => {
      const reads = pending.current;
      while (
        document.visibilityState !== "hidden" &&
        (reads.keys.size > 0 || reads.transcriptFrom !== null)
      ) {
        const keys = [...reads.keys.values()];
        const from = reads.transcriptFrom;
        // A read of the whole list brings the changed messages with the rest.
        const isListRead = reads.keys.has(hashKey(listKey));
        // Only the batch can cancel a first page, so reconnects let its replacement finish.
        if (isListRead) cancelFirstPage(listKey);
        if (reads.keys.has(hashKey(timelineKey))) cancelFirstPage(timelineKey);
        reads.keys.clear();
        reads.transcriptFrom = null;
        // A read already under way may predate the change, so it starts again; only queries the
        // page shows read, and the rest read once they show.
        const batch: Array<Promise<unknown>> = keys.map((queryKey) =>
          queryClient.invalidateQueries({ queryKey, exact: true }),
        );
        if (from !== null && !isListRead) batch.push(readChangedMessages(from));
        // oxlint-disable-next-line no-await-in-loop -- one batch at a time, so the next merges what arrives during this one
        await Promise.all(batch);
      }
      // In the step the loop ends, so a read asked just after starts a batch of its own.
      reads.isReading = false;
    };
    const readPending = async () => {
      const reads = pending.current;
      if (reads.isReading) return;
      reads.isReading = true;
      // `.catch`, not a `try` block, which React Compiler can't compile here.
      await readBatches().catch((error: unknown) => {
        reads.isReading = false;
        throw error;
      });
    };
    const askKeys = (keys: readonly QueryKey[]) => {
      for (const queryKey of keys) pending.current.keys.set(hashKey(queryKey), queryKey);
      // No read rejects; each failure shows in its own panel.
      void readPending();
    };
    const askTranscriptFrom = (from: string) => {
      pending.current.transcriptFrom = earliest(pending.current.transcriptFrom, from);
      // The read doesn't reject; a failure shows in the conversation.
      void readPending();
    };
    // Once the list's own read has every page, the transcript reads on from where a change asked
    // while it ran; a failed list shows its own error, whose retry reads every message.
    const readAfterList = () => {
      const { afterListFrom, catchUp } = pending.current;
      if (afterListFrom === null && catchUp === null) return;
      const list = queryClient.getQueryState(listKey);
      const isListDone =
        queryClient.isFetching({ queryKey: listKey, exact: true }) === 0 &&
        list?.status !== "pending" &&
        list?.data?.pages.at(-1)?.data.next_page_token == null;
      if (!isListDone) return;
      pending.current.afterListFrom = null;
      pending.current.catchUp = null;
      if (list?.status !== "success" || list.data === undefined) return;
      if (catchUp !== null) {
        const from = catchUp === "expanded" ? expandedTranscriptFrom(list.data) : null;
        // Query replaces all cached pages together. Splicing one page would hide the rest.
        if (from !== null && list.data.pages.length > 1) {
          askKeys([listKey]);
          return;
        }
        const last = list.data.pages.findLast((page) => page.data.items.length > 0);
        const position = from ?? last?.data.items.at(-1)?.position;
        if (position === undefined) askKeys([listKey]);
        else askTranscriptFrom(earliest(afterListFrom, position));
      } else if (afterListFrom !== null) {
        askTranscriptFrom(afterListFrom);
      }
    };
    const listHash = hashKey(listKey);
    const unsubscribe = queryClient.getQueryCache().subscribe(({ query }) => {
      if (query.queryHash === listHash) readAfterList();
    });

    // The first open and each open after a gap must check for missed rewrites. Keep this
    // separate from a refresh already waiting for pagination, since the feed may never reopen.
    let hasFeedGap = true;
    const handleFeedGap = () => {
      hasFeedGap = true;
    };

    // A feed opened after no event holds nothing from before it opened, so what changed since the
    // page's own reads is read once: the facts, the timeline, and the transcript's suffix.
    // Steps stored with no change to the facts leave their settle time as it was, so
    // the settle's re-read wouldn't catch them.
    const handleOpen = () => {
      if (lastEventId.current !== null) return;
      const keys = [...factsKeys(sessionId), timelineKey];
      const list = queryClient.getQueryState(listKey);
      if (list?.data === undefined) {
        // The batch restarts the first page after the subscription, covering the gap itself.
        pending.current.catchUp = null;
        hasFeedGap = false;
        askKeys([...keys, listKey]);
        return;
      }
      // A read still running at open may hold an older snapshot. The list key also
      // prefixes the query for changed messages, so this covers both kinds of read.
      if (hasFeedGap || queryClient.isFetching({ queryKey: listKey }) > 0) {
        pending.current.catchUp = "expanded";
      } else pending.current.catchUp ??= "suffix";
      hasFeedGap = false;
      askKeys(keys);
      // A preview only needs the current page restarted. A larger read catches up after
      // pagination, so reconnects must let it finish.
      if (
        list.fetchStatus === "fetching" &&
        list.fetchMeta?.fetchMore?.direction === "forward" &&
        expandedTranscriptFrom(list.data) === null
      ) {
        // A failure shows in the transcript's page error.
        void fetchNextMessages();
      }
      readAfterList();
    };
    const handleMessage = (message: MessageEvent<string>) => {
      if (message.lastEventId !== "") lastEventId.current = message.lastEventId;
      // An event of a kind this build doesn't know yet changes nothing it shows.
      const parsed = LiveEvent.safeParse(JSON.parse(message.data));
      if (!parsed.success) return;
      const event = parsed.data;
      switch (event.kind) {
        case "resync":
          askKeys([...factsKeys(sessionId), timelineKey, listKey]);
          return;
        case "session_changed":
          if (event.session_id === sessionId && event.part === "transcript") {
            askTranscriptFrom(event.from);
            return;
          }
          askKeys(changedKeys(sessionId, event));
          return;
        case "tick":
        case "state_changed":
          return;
        // A feed that names a session carries neither.
        case "alert":
        case "normalizer_progress":
          return;
        default: {
          const unknown: never = event;
          throw new Error(`cannot read live event ${JSON.stringify(unknown)}`);
        }
      }
    };

    let feed: LiveFeed | null = null;
    const listen = () => {
      // Once the facts name the tree, every change to its facts; after the last event, or from now.
      feed = openFeed({
        session: sessionId,
        ...(treeId === null ? {} : { tree: treeId }),
        ...(lastEventId.current === null ? {} : { lastEventId: lastEventId.current }),
      });
      feed.addEventListener("open", handleOpen);
      feed.addEventListener("error", handleFeedGap);
      feed.addEventListener("message", handleMessage);
    };
    const closeFeed = () => {
      if (feed === null) return;
      handleFeedGap();
      feed.close();
      feed = null;
    };
    const handleVisibilityChange = () => {
      if (document.visibilityState === "hidden") {
        closeFeed();
        return;
      }
      if (feed === null) listen();
      // Reads asked before the tab hid run now; neither rejects.
      void readPending();
    };
    if (document.visibilityState !== "hidden") listen();
    document.addEventListener("visibilitychange", handleVisibilityChange);
    return () => {
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      unsubscribe();
      closeFeed();
    };
  }, [sessionId, treeId, openFeed, queryClient, refetchChangedMessages, fetchNextMessages]);

  return changedMessages;
}
