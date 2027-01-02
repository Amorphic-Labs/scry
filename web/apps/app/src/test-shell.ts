import {
  getGetNotificationsMockHandler,
  getSessionPageMockHandler,
} from "@scry/api/endpoints/notifications/notifications.msw";
import { getInboxMockHandler } from "@scry/api/endpoints/attention/attention.msw";
import { getChangeMarkersMockHandler } from "@scry/api/endpoints/changes/changes.msw";
import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { getListAlertsMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import { getHistoryImportMockHandler } from "@scry/api/endpoints/pipeline/pipeline.msw";
import { getUncountedMockHandler } from "@scry/api/endpoints/pipeline-health/pipeline-health.msw";
import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";

/**
 * Quiet answers to the reads the app's frame makes on every page (the menu's counts and its System
 * health dot, the top bar's time zones), to the history import's progress, to the change markers
 * the Usage, Latency and Tools heroes read and to what Usage and a session leave out of their
 * totals, for a page test's `setupServer(...shellHandlers)`. A test's own `server.use` handlers
 * come first.
 */
export const shellHandlers = [
  getGetNotificationsMockHandler({ destinations: [] }),
  getSessionPageMockHandler(),
  getChangeMarkersMockHandler({ markers: [], is_truncated: false }),
  getHistoryImportMockHandler({
    is_importing: false,
    is_waiting_for_disk: false,
    sessions_ready: 0,
    sessions_total: 0,
  }),
  getInboxMockHandler({ items: [] }),
  getListAlertsMockHandler({ alerts: [] }),
  getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
  getListSessionsMockHandler({
    items: [],
    next_page_token: null,
    session_count: 0,
    facets: { harness: [], status: [], model: [], cwd: [], project: [] },
    as_of: "2026-01-01T00:00:00Z",
  }),
  getUncountedMockHandler({
    own_reply_count: 0,
    next_page_token: null,
    reply_count: 0,
    record_count: 0,
    records: [],
    paths: [],
  }),
];
