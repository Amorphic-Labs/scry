import { createFileRoute } from "@tanstack/react-router";
import { SessionPage } from "./-components/session-page";
import {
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
  // Another session's page starts fresh: no fold, selection or filter carries over.
  return <SessionPage key={sessionId} sessionId={sessionId} />;
}
