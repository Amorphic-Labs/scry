import { SkeletonRows } from "./ui/skeleton";

/**
 * The router's pending page, which is also the SPA shell's content until the bundle loads: one
 * section, its 44px title row and its 32px rows drawn empty while the data arrives (web/DESIGN.md
 * "States"). `just web-check` greps the built shell for its exact `<output>Loading…</output>` markup.
 */
export function RoutePending() {
  return (
    <main className="flex flex-col section-gap page-grid">
      <section className="flex flex-col bg-card">
        <div className="section-head text-xs text-muted-foreground">
          <output>Loading…</output>
        </div>
        <SkeletonRows rows={8} />
      </section>
    </main>
  );
}
