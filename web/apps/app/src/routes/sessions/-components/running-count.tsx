import { useQuery } from "@tanstack/react-query";
import { Badge } from "#/components/ui/badge";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { runningCountText, runningSessionsOptions } from "#/lib/running-sessions";
import { RUNNING_POLL_MS } from "#/lib/time-range";

/** How many sessions are running now, as the Sessions tab's count; nothing when none are. */
export function RunningCount() {
  const running = useQuery({ ...runningSessionsOptions(), refetchInterval: RUNNING_POLL_MS });
  if (running.data === undefined) return null;
  const text = runningCountText(running.data.data);
  if (text === "0") return null;
  return (
    <Tooltip>
      <TooltipTrigger render={<Badge variant="count" />}>{text}</TooltipTrigger>
      <TooltipContent>{text} running</TooltipContent>
    </Tooltip>
  );
}
