import type { ErrorComponentProps } from "@tanstack/react-router";
import { Link } from "@tanstack/react-router";
import { Button } from "#/components/ui/button";
import { PanelError } from "#/components/ui/panel-error";
import { describeError } from "#/lib/problem";

/**
 * The router's error page, for a page that failed as a whole (web/DESIGN.md "States"): one section,
 * its title row, then the one error row in plain words, the raw error in its tooltip, with a retry
 * that renders the route again and a way home.
 */
export function RouteError({ error, reset }: ErrorComponentProps) {
  const { message, detail } = describeError(error);
  return (
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">This page couldn&apos;t load</h1>
      <section className="flex flex-col bg-card">
        <div className="section-head">
          <h2 className="section-title">This page couldn&apos;t load</h2>
        </div>
        <PanelError
          message={message}
          detail={detail}
          lastGoodTime={null}
          onRetry={reset}
          retryLabel="Try again"
          actions={
            <Button variant="ghost" nativeButton={false} render={<Link to="/" />}>
              Go to Home
            </Button>
          }
        />
      </section>
    </main>
  );
}
