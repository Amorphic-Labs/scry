/** A page observes the feed opening, losing its connection and delivering events. */
export interface LiveFeed {
  addEventListener: {
    (type: "open" | "error", listener: () => void): void;
    (type: "message", listener: (message: MessageEvent<string>) => void): void;
  };
  close: () => void;
}

/** What a page asks of the live feed; an empty query asks for every event. */
export interface LiveQuery {
  /** Keeps only session changes: this session's. */
  readonly session?: string;
  /** Keeps only session changes: those naming this tree, beside `session`'s. */
  readonly tree?: string;
  /** The id of the last event a feed received, so the new feed resumes after it. */
  readonly lastEventId?: string;
}

/**
 * Opens the live feed for `query`; a test passes a fake, since neither Node nor happy-dom has
 * `EventSource`.
 */
export type OpenLiveFeed = (query: LiveQuery) => LiveFeed;

/** The live feed's address for `query`. */
export function liveFeedUrl(query: LiveQuery): string {
  const search = new URLSearchParams();
  if (query.session !== undefined) search.set("session", query.session);
  if (query.tree !== undefined) search.set("tree", query.tree);
  if (query.lastEventId !== undefined) search.set("last_event_id", query.lastEventId);
  const params = search.toString();
  return params === "" ? "/api/v0/live" : `/api/v0/live?${params}`;
}

/** The server's live feed. Its operation is left out of the generated client (orval.config.ts). */
export function openLiveFeed(query: LiveQuery): LiveFeed {
  return new EventSource(liveFeedUrl(query));
}
