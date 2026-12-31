import type { ListSessionsQueryResult } from "@scry/api/endpoints/sessions/sessions";
import { useListSessions } from "@scry/api/endpoints/sessions/sessions";
import { listSessionsParamsLimitMax } from "@scry/api/model";
import type { ListSessionsParams, SessionSummaryOutput, TreeNodeOutput } from "@scry/api/model";

/**
 * How far from a root session's start its adjacent sessions are looked for: `ms` in milliseconds,
 * and `label` as the arrows' tooltips name it.
 */
export const ADJACENT_WINDOW = { ms: 86_400_000, label: "a day" } as const;

/**
 * The session one arrow opens: unknown while its list's read is pending or has failed, none at the
 * list's end.
 */
export type AdjacentSession =
  | { readonly status: "unknown" }
  | { readonly status: "none" }
  | { readonly status: "found"; readonly sessionId: string };

/** The sessions listed just above and below one session, and the list they come from. */
export interface AdjacentSessions {
  /**
   * The Sessions list's roots, for a session that roots its tree, or a subagent's siblings in its
   * tree.
   */
  readonly list: "roots" | "siblings";
  /** A root's newer session, or a subagent's previous sibling. */
  readonly above: AdjacentSession;
  /** A root's older session, or a subagent's next sibling. */
  readonly below: AdjacentSession;
}

type ListItems = ListSessionsQueryResult["data"]["items"];

// How many roots the older read takes: `session`, any root that started in the same millisecond,
// and the one under them.
const OLDER_READ_LIMIT = 10;

/**
 * The read of the roots of the day before `session` started, up to the millisecond after its start,
 * newest first: it lists `session` near its top, after any root that started in the same
 * millisecond and sorts above it, and its older session just after it. `to` excludes its own
 * instant, so it ends a millisecond late.
 */
function olderParams(session: SessionSummaryOutput): ListSessionsParams {
  const startMs = Date.parse(session.start);
  return {
    from: new Date(startMs - ADJACENT_WINDOW.ms).toISOString(),
    to: new Date(startMs + 1).toISOString(),
    origin: session.is_background ? "background" : "person",
    sort: "started",
    direction: "desc",
    running_first: false,
    first_prompts: false,
    limit: OLDER_READ_LIMIT,
  };
}

/**
 * The read of the roots of the day after `session` started, newest first, which lists `session`
 * near its end and its newer session just before it.
 */
function newerParams(session: SessionSummaryOutput): ListSessionsParams {
  const startMs = Date.parse(session.start);
  return {
    from: session.start,
    to: new Date(startMs + ADJACENT_WINDOW.ms).toISOString(),
    origin: session.is_background ? "background" : "person",
    sort: "started",
    direction: "desc",
    running_first: false,
    first_prompts: false,
    limit: listSessionsParamsLimitMax,
  };
}

/**
 * The id of the root listed just after `sessionId` in `items`, newest first: its older session;
 * null when it ends the list, or isn't in it.
 */
function olderSessionId(items: ListItems, sessionId: string): string | null {
  // shortcut: more than 9 roots that started in the same millisecond leave it off the page, so it
  // shows no older session; read the next page if an install ever starts that many at once.
  const index = items.findIndex((item) => item.session.id === sessionId);
  return index === -1 ? null : (items[index + 1]?.session.id ?? null);
}

/**
 * The id of the root listed just before `sessionId` in `items`, newest first: its newer session;
 * null when it leads the list, or isn't in it.
 */
function newerSessionId(items: ListItems, sessionId: string): string | null {
  // shortcut: a day of more than 1,000 roots after this one leaves it off the page, so it shows no
  // newer session; read the next pages when an install starts that many.
  const index = items.findIndex((item) => item.session.id === sessionId);
  return index > 0 ? (items[index - 1]?.session.id ?? null) : null;
}

/**
 * The ids of the siblings just above and below `sessionId` in `nodes`, the sessions under the same
 * parent in the tree's order, as the Tree tab nests them; null at either end.
 */
function adjacentSiblingIds(
  nodes: readonly TreeNodeOutput[],
  sessionId: string,
): { readonly above: string | null; readonly below: string | null } {
  const own = nodes.find((node) => node.session.id === sessionId);
  if (own === undefined) return { above: null, below: null };
  const siblings = nodes.filter(
    (node) => node.tree_parent_session_id === own.tree_parent_session_id,
  );
  const index = siblings.findIndex((node) => node.session.id === sessionId);
  return {
    above: siblings[index - 1]?.session.id ?? null,
    below: siblings[index + 1]?.session.id ?? null,
  };
}

const UNKNOWN: AdjacentSession = { status: "unknown" };

function adjacent(sessionId: string | null): AdjacentSession {
  return sessionId === null ? { status: "none" } : { status: "found", sessionId };
}

/**
 * The sessions above and below `session` in its list: for a session that roots its own tree, its
 * newer and older roots in the Sessions list's order, read from the list within a day of its start;
 * for a subagent, its siblings in its tree (`nodes`), with no read. Each is unknown until
 * `session`, and the read or `nodes`, arrive.
 */
export function useAdjacentSessions(
  session: SessionSummaryOutput | undefined,
  nodes: readonly TreeNodeOutput[] | undefined,
): AdjacentSessions {
  // A fork, or a subagent whose parent isn't stored, roots its own tree, and the Sessions list
  // lists it as a root.
  const root =
    session !== undefined && session.root_session_id === session.id ? session : undefined;
  // A disabled read still needs its parameters; these are never sent.
  const unsent: ListSessionsParams = { from: "", to: "" };
  const older = useListSessions(root === undefined ? unsent : olderParams(root), {
    query: { enabled: root !== undefined },
  });
  const newer = useListSessions(root === undefined ? unsent : newerParams(root), {
    query: { enabled: root !== undefined },
  });
  if (session === undefined) return { list: "roots", above: UNKNOWN, below: UNKNOWN };
  if (root === undefined) {
    if (nodes === undefined) return { list: "siblings", above: UNKNOWN, below: UNKNOWN };
    const { above, below } = adjacentSiblingIds(nodes, session.id);
    return { list: "siblings", above: adjacent(above), below: adjacent(below) };
  }
  return {
    list: "roots",
    above:
      newer.data === undefined
        ? UNKNOWN
        : adjacent(newerSessionId(newer.data.data.items, session.id)),
    below:
      older.data === undefined
        ? UNKNOWN
        : adjacent(olderSessionId(older.data.data.items, session.id)),
  };
}
