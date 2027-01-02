import type { PublishedArtifactOutput } from "@scry/api/model";
import GitPullRequestIcon from "lucide-react/icons/git-pull-request";
import { formatValue } from "#/components/charts/format";
import { CappedList } from "#/components/ui/capped-list";
import type { CappedPlace } from "#/components/ui/capped-list";
import { InfoTip } from "#/components/ui/info-tip";
import { LinkHost } from "#/components/ui/link-host";
import { TruncatedText } from "#/components/ui/truncated-text";
import { outsideLink } from "#/lib/outside-link";
import { cn } from "cn";

type PullRequest = Extract<PublishedArtifactOutput, { kind: "pull_request" }>;

interface PullRequestLinksProps {
  /** The session's artifacts, in the order the API sends them. */
  artifacts: readonly PublishedArtifactOutput[];
  /**
   * Where the chips sit: a header shows three, each named by its repository where they span
   * several; a list row shows one, by its number alone, and leaves the repository to its hover and
   * the popover.
   */
  variant: "header" | "row";
}

/**
 * A session's pull requests as chips, in the API's order: the ones it opened capped by `variant`,
 * then the ones it only referenced folded into one "+N referenced" button (a bare "+N" in a list
 * row) whose popover lists them. A chip reads "#141", or "notes#141" when the session's pull
 * requests span more than one repository, except in a list row's line, which leaves the repository
 * to its hover and the popover; each holds its whole name and title on hover.
 */
export function PullRequestLinks({ artifacts, variant }: PullRequestLinksProps) {
  const pullRequests = artifacts.filter((artifact) => artifact.kind === "pull_request");
  const opened = pullRequests.filter((pullRequest) => pullRequest.role === "opened");
  const referenced = pullRequests.filter((pullRequest) => pullRequest.role === "referenced");
  const hasSeveralRepositories = new Set(pullRequests.map((pr) => pr.repository)).size > 1;
  const isRepositoryNamed = (place: CappedPlace) =>
    hasSeveralRepositories && (variant === "header" || place === "popover");
  return (
    <>
      <CappedList
        items={opened}
        limit={variant === "header" ? 3 : 1}
        noun="pull requests"
        keyOf={(pullRequest) => pullRequest.url}
        renderItem={(pullRequest, place) => (
          <PullRequestLink
            pullRequest={pullRequest}
            place={place}
            variant={variant}
            isRepositoryNamed={isRepositoryNamed(place)}
          />
        )}
      />
      {referenced.length > 0 && (
        <InfoTip
          label={`Show ${formatValue(referenced.length, "count")} referenced pull requests`}
          trigger={
            <span className="relative z-1 text-xs text-muted-foreground">
              {/* A row keeps its title's room: "+4" there, its popover names them. */}+
              {formatValue(referenced.length, "count")}
              {variant === "header" && " referenced"}
            </span>
          }
        >
          <ul className="flex flex-wrap gap-x-3 gap-y-1">
            {referenced.map((pullRequest) => (
              <li key={pullRequest.url} className="flex min-w-0 *:break-all *:whitespace-normal">
                <PullRequestLink
                  pullRequest={pullRequest}
                  place="popover"
                  variant={variant}
                  isRepositoryNamed={isRepositoryNamed("popover")}
                />
              </li>
            ))}
          </ul>
        </InfoTip>
      )}
    </>
  );
}

function PullRequestLink({
  pullRequest,
  place,
  variant,
  isRepositoryNamed,
}: {
  pullRequest: PullRequest;
  place: CappedPlace;
  variant: PullRequestLinksProps["variant"];
  isRepositoryNamed: boolean;
}) {
  const { repository, number, title, url } = pullRequest;
  const name = `#${String(number)}`;
  const opened = outsideLink(url);
  const shown = (
    <>
      {variant === "row" && <GitPullRequestIcon aria-hidden="true" className="size-3.5 shrink-0" />}
      {isRepositoryNamed ? `${repository.split("/").at(-1) ?? repository}${name}` : name}
    </>
  );
  // Above a row's stretched link, so the pointer reaches it. In its line it keeps its number
  // whole; in the popover a long name wraps.
  // A header's fact reads as plain text, as its neighbours do; a row's chip wears the icon.
  const className = cn(
    "relative z-1 inline-flex items-center gap-1 text-xs",
    variant === "header" ? "text-foreground" : "text-muted-foreground",
    place === "line" ? "shrink-0" : "min-w-0",
  );
  // The pull request's repository and title in the shared tooltip, and where its link leads.
  const tip = `${repository}${name}${title === null ? "" : `: ${title}`}`;
  if (opened === null) {
    return (
      <TruncatedText tip={tip} className={className}>
        {shown}
      </TruncatedText>
    );
  }
  return (
    <TruncatedText
      tip={
        <>
          {tip}
          <LinkHost host={opened.host} />
        </>
      }
      // oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the name is the link's text, passed as TruncatedText's children
      render={<a href={opened.href} target="_blank" rel="noreferrer" />}
      className={cn(className, "hover:text-foreground hover:underline")}
    >
      {shown}
    </TruncatedText>
  );
}
