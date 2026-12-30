import ReceiptIcon from "lucide-react/icons/receipt";
import { createElement, lazy } from "react";
import { PanelError } from "#/components/ui/panel-error";
import { describeError } from "#/lib/problem";
import type { Feature } from "#/lib/slots";

// The shell registers the section on every route. Only opening it needs the pricing editors.
const UsageCostSettings = lazy(() =>
  import("./-components/usage-cost-settings").then(
    (module) => ({ default: module.UsageCostSettings }),
    // React caches a rejected lazy import. Reloading keeps the selected section in the URL.
    (error: unknown) => ({
      default: () =>
        createElement(PanelError, {
          message: "Couldn’t load usage and cost settings.",
          detail: describeError(error).detail,
          lastGoodTime: null,
          retryLabel: "Reload page",
          onRetry: () => globalThis.location.reload(),
        }),
    }),
  ),
);

/** The usage feature's slot registrations. */
export const feature: Feature = {
  id: "usage",
  nav: [{ label: "Usage", to: "/usage" }],
  settingsSections: [{ title: "Usage and cost", icon: ReceiptIcon, component: UsageCostSettings }],
};
