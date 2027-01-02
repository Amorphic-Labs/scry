import type { TimelineStepOutput } from "@scry/api/model";
import { cn } from "cn";
import GitBranchIcon from "lucide-react/icons/git-branch";
import GitCommitHorizontalIcon from "lucide-react/icons/git-commit-horizontal";
import GitPullRequestIcon from "lucide-react/icons/git-pull-request";
import type { ReactElement } from "react";
import { countOf, formatDuration } from "#/components/charts/format";
import { Button, buttonVariants } from "#/components/ui/button";
import { LinkHost } from "#/components/ui/link-host";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { outsideLink } from "#/lib/outside-link";
import { spanFraction } from "./session-steps";
import type { Span } from "./session-steps";
import { percent } from "./timeline-lane";
import type { LaneStyle } from "./timeline-lane";
import { TrackRow } from "./track-row";

/** A mark on the Git track: a commit, which selects its shell call, or a pull request, which opens. */
export type GitMark =
  | { readonly kind: "commit"; readonly step: TimelineStepOutput; readonly label: string }
  | {
      readonly kind: "pull_request";
      readonly key: string;
      readonly atMs: number;
      readonly url: string;
      readonly label: string;
    };

interface GitTrackProps {
  marks: readonly GitMark[];
  /** The session's span, which a mark's time counts from. */
  span: Span;
  /** The part of `span` the lane draws: all of it, or the flame graph's zoom. */
  drawn: Span;
  /** Jumps to the shell call that made a commit whose mark is clicked. */
  onJump: (step: TimelineStepOutput) => void;
}

/**
 * The session's commits and pull requests at their times: each commit where the shell call that made
 * it ran, each pull request where the session first named it.
 */
export function GitTrack({ marks, span, drawn, onJump }: GitTrackProps) {
  const commitCount = marks.filter((mark) => mark.kind === "commit").length;
  const pullRequestCount = marks.length - commitCount;
  const meta = [
    ...(commitCount > 0 ? [countOf(commitCount, "commit")] : []),
    ...(pullRequestCount > 0 ? [countOf(pullRequestCount, "PR")] : []),
  ].join(", ");
  return (
    <TrackRow
      icon={<GitBranchIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />}
      name="Git"
      height="marks"
      meta={meta === "" ? "none" : meta}
    >
      {marks.length === 0 ? (
        <span className="absolute inset-y-0 flex items-center text-muted-foreground">
          No commits or pull requests
        </span>
      ) : (
        marks.map((mark) => (
          <GitMarkView
            key={mark.kind === "commit" ? mark.step.id : mark.key}
            mark={mark}
            span={span}
            drawn={drawn}
            onJump={onJump}
          />
        ))
      )}
    </TrackRow>
  );
}

function GitMarkView({
  mark,
  span,
  drawn,
  onJump,
}: {
  mark: GitMark;
  span: Span;
  drawn: Span;
  onJump: (step: TimelineStepOutput) => void;
}) {
  const atMs = mark.kind === "commit" ? Date.parse(mark.step.start) : mark.atMs;
  // A mark outside the session sits on its edge; one outside the drawn part isn't drawn.
  const placedMs = Math.min(span.endMs, Math.max(span.startMs, atMs));
  if (placedMs < drawn.startMs || placedMs > drawn.endMs) return null;
  const at = spanFraction(drawn, placedMs);
  const opened = mark.kind === "commit" ? null : outsideLink(mark.url);
  const label =
    atMs < span.startMs
      ? `${mark.label} before the first step`
      : `${mark.label} at +${formatDuration(atMs - span.startMs)}`;
  return (
    <Tooltip>
      <TooltipTrigger
        render={markControl(
          mark,
          {
            "aria-label": label,
            style: { "--at": percent(at) } satisfies LaneStyle,
            className: "absolute top-1/2 left-(--at) -translate-1/2",
          },
          onJump,
        )}
      >
        {mark.kind === "commit" ? (
          <GitCommitHorizontalIcon aria-hidden="true" className="size-3.5" />
        ) : (
          <GitPullRequestIcon aria-hidden="true" className="size-3.5" />
        )}
      </TooltipTrigger>
      <TooltipContent>
        {label}
        {opened !== null && <LinkHost host={opened.host} />}
      </TooltipContent>
    </Tooltip>
  );
}

interface PlacedProps {
  readonly "aria-label": string;
  readonly style: LaneStyle;
  readonly className: string;
}

/** What a mark does: a commit jumps to its step, and a pull request opens where the app may. */
function markControl(
  mark: GitMark,
  placed: PlacedProps,
  onJump: (step: TimelineStepOutput) => void,
): ReactElement {
  if (mark.kind === "commit") {
    return <Button variant="ghost" size="icon-2xs" {...placed} onClick={() => onJump(mark.step)} />;
  }
  const opened = outsideLink(mark.url);
  if (opened === null) return <Button variant="ghost" size="icon-2xs" {...placed} aria-disabled />;
  return (
    // A link styled as the kit's icon button, so it keeps a link's role.
    <a
      href={opened.href}
      target="_blank"
      rel="noreferrer"
      aria-label={placed["aria-label"]}
      style={placed.style}
      className={cn(buttonVariants({ variant: "ghost", size: "icon-2xs" }), placed.className)}
    />
  );
}
