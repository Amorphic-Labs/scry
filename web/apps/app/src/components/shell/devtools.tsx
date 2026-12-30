import { TanStackDevtools } from "@tanstack/react-devtools";
import { ReactQueryDevtoolsPanel } from "@tanstack/react-query-devtools";
import { TanStackRouterDevtoolsPanel } from "@tanstack/react-router-devtools";

/** TanStack Devtools with the Router and Query panels; `__root.tsx` loads it only in development. */
export function Devtools() {
  return (
    <TanStackDevtools
      // The trigger stays hidden until its corner is hovered, so it never covers the page.
      config={{ triggerHidden: true }}
      plugins={[
        { name: "TanStack Router", render: <TanStackRouterDevtoolsPanel /> },
        { name: "TanStack Query", render: <ReactQueryDevtoolsPanel /> },
      ]}
    />
  );
}
