import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { HeaderCrumbs } from "#/components/shell/header-slots";
import { Fragment } from "react";
import type { ReactNode } from "react";

/**
 * A monitor page's place after "Monitors" in the header bar, each crumb behind a chevron, such as
 * "› Tool failing › Edit"; `title` is the page's heading, for screen readers and, on a phone,
 * where the header bar has no room for crumbs, as the page's first row.
 */
export function MonitorCrumbs({ title, crumbs }: { title: string; crumbs: readonly ReactNode[] }) {
  return (
    <>
      <h1 className="truncate px-5 py-2 text-sm font-medium sm:sr-only">{title}</h1>
      <HeaderCrumbs>
        <nav aria-label="Breadcrumb" className="min-w-0 max-sm:hidden">
          <ol className="flex min-w-0 items-center gap-1.5 text-muted-foreground">
            {crumbs.map((crumb, index) => (
              // oxlint-disable-next-line react/no-array-index-key -- a page's crumbs never reorder
              <Fragment key={index}>
                <li aria-hidden="true" className="shrink-0">
                  <ChevronRightIcon className="size-3.25" />
                </li>
                <li
                  aria-current={index === crumbs.length - 1 ? "page" : undefined}
                  // "Edit" keeps its width, and the name before it gives way.
                  className="flex min-w-0 items-center gap-2 last:text-foreground last:not-nth-2:shrink-0"
                >
                  {crumb}
                </li>
              </Fragment>
            ))}
          </ol>
        </nav>
      </HeaderCrumbs>
    </>
  );
}
