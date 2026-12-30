import { MonitorCategory } from "@scry/api/model";
import { z } from "zod";
import { OVERVIEW_FIGURES } from "./overview-data";

/** States the monitor list and its URL filter recognize. */
export const STATE_IDS = ["firing", "pending", "ok", "off"] as const;
/** Origins available in the monitor list’s filter. */
export const ORIGIN_IDS = ["builtin", "custom"] as const;

/** The page's URL filters: a facet's picked values, any of which a row may carry; none shows all. */
export const monitorsSearchSchema = z.object({
  state: z.array(z.enum(STATE_IDS)).optional().catch(undefined),
  category: z.array(MonitorCategory).optional().catch(undefined),
  origin: z.array(z.enum(ORIGIN_IDS)).optional().catch(undefined),
  /** The table's sort, left out while it is the default. */
  sort: z.enum(["name", "fired"]).optional().catch(undefined),
  direction: z.enum(["ascending", "descending"]).optional().catch(undefined),
});

/** The history panel's tabs: the monitor's firings or matches, and its runs. */
export const HISTORY_TABS = ["main", "runs"] as const;

/** The overview's figure, optional 24 h span and history tab. Its initial span is seven days. */
export const overviewSearchSchema = z.object({
  figure: z.enum(OVERVIEW_FIGURES).optional().catch(undefined),
  span: z.literal("24h").optional().catch(undefined),
  tab: z.enum(HISTORY_TABS).optional().catch(undefined),
});
