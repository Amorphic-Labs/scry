import type { Feature } from "#/lib/slots";
import { feature as latency } from "#/routes/latency/-feature";
import { feature as monitors } from "#/routes/monitors/-feature";
import { feature as pipeline } from "#/routes/settings/pipeline/-feature";
import { feature as query } from "#/routes/query/-feature";
import { feature as sessions } from "#/routes/sessions/-feature";
import { feature as tools } from "#/routes/tools/-feature";
import { feature as usage } from "#/routes/usage/-feature";

/**
 * The features the shell composes, each registered in its route folder's `-feature.ts`; a
 * feature's pages, if any, are file routes under `src/routes/<id>/`. Their order is the nav's
 * (Sessions, Usage, Tools, Latency, Monitors, Pipeline, Query).
 */
export const features: readonly Feature[] = [
  sessions,
  usage,
  tools,
  latency,
  monitors,
  pipeline,
  query,
];
