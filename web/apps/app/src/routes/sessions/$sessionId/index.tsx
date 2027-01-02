import { sessionPage } from "@scry/api/endpoints/notifications/notifications";
import { useEffect } from "react";
import { createFileRoute, redirect } from "@tanstack/react-router";
import { SessionPage } from "./-components/session-page";
import {
  fetchNamedSessionId,
  prefetchSession,
  prefetchSessionHeader,
  sessionSearchSchema,
} from "./-components/session-queries";

export const Route = createFileRoute("/sessions/$sessionId/")({
  validateSearch: sessionSearchSchema,
  // The page reads no time range, and reads again where the live feed says its session changed.
  staticData: { time: "none", hasMoney: true },
  // The tab chooses the first page size. All tabs share the same complete histories and keys.
  loaderDeps: ({ search }) => ({ tab: search.tab }),
  beforeLoad: async ({ context: { queryClient }, params, search }) => {
    const sessionId = await fetchNamedSessionId(queryClient, params.sessionId);
    if (sessionId !== params.sessionId) {
      // oxlint-disable-next-line typescript/only-throw-error -- Router's notFound() and redirect() are control flow
      throw redirect({ to: "/sessions/$sessionId", params: { sessionId }, search, replace: true });
    }
  },
  loader: ({ context: { queryClient }, params, preload, deps }) => {
    if (preload) {
      prefetchSessionHeader(queryClient, params.sessionId);
      return;
    }
    prefetchSession(queryClient, params.sessionId, deps);
  },
  head: ({ params }) => ({ meta: [{ title: `Session ${params.sessionId} · scry` }] }),
  component: SessionRoute,
});

function SessionRoute() {
  const { sessionId } = Route.useParams();
  useEffect(() => {
    const tab = crypto.randomUUID();
    let revision = 0;
    const report = (visible: boolean) => {
      revision += 1;
      // A missed update recovers at the next heartbeat or when the nine-second lease expires.
      void sessionPage(
        { tab_id: tab, revision, session_id: visible ? sessionId : null },
        { keepalive: true },
      ).catch(() => undefined);
    };
    const active = () => document.visibilityState === "visible" && document.hasFocus();
    const update = () => report(active());
    const leave = () => report(false);
    const timer = globalThis.setInterval(() => {
      if (active()) report(true);
    }, 3000);
    update();
    document.addEventListener("visibilitychange", update);
    globalThis.addEventListener("focus", update);
    globalThis.addEventListener("blur", leave);
    globalThis.addEventListener("pagehide", leave);
    return () => {
      globalThis.clearInterval(timer);
      document.removeEventListener("visibilitychange", update);
      globalThis.removeEventListener("focus", update);
      globalThis.removeEventListener("blur", leave);
      globalThis.removeEventListener("pagehide", leave);
      leave();
    };
  }, [sessionId]);
  // Another session's page starts fresh: no fold, selection or filter carries over.
  return <SessionPage key={sessionId} sessionId={sessionId} />;
}
