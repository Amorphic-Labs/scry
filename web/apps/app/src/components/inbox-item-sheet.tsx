import { useSnoozeWait } from "@scry/api/endpoints/notifications/notifications";
import {
  getInboxQueryKey,
  getListMutesQueryKey,
  useAcknowledge,
  useMute,
  useUnmute,
  useWithdrawAcknowledgement,
} from "@scry/api/endpoints/attention/attention";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import type {
  AlertStateOutput,
  InboxItemOutput,
  InboxSessionOutput,
  InboxSubjectOutput,
} from "@scry/api/model";
import { useQueryClient } from "@tanstack/react-query";
import type { QueryKey } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import BellOffIcon from "lucide-react/icons/bell-off";
import BellRingIcon from "lucide-react/icons/bell-ring";
import CheckIcon from "lucide-react/icons/check";
import HourglassIcon from "lucide-react/icons/hourglass";
import PencilIcon from "lucide-react/icons/pencil";
import type { RefObject } from "react";
import SquareArrowOutUpRightIcon from "lucide-react/icons/square-arrow-out-up-right";
import {
  formatAxisMoment,
  formatClockTime,
  formatDuration,
  NO_VALUE,
} from "#/components/charts/format";
import { SessionName } from "#/components/session-name";
import { Badge } from "#/components/ui/badge";
import { Button, buttonVariants } from "#/components/ui/button";
import { HarnessBadge } from "#/components/ui/harness-badge";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { FactGrid } from "#/components/ui/fact-grid";
import type { Fact } from "#/components/ui/fact-grid";
import { Section } from "#/components/ui/section";
import { Sheet, SheetContent, SheetTitle } from "#/components/ui/sheet";
import { Status } from "#/components/ui/status";
import { folderName } from "#/lib/folder-name";
import type { AccountDisplayNames } from "#/lib/group-label";
import { harnessName, isHarness } from "#/lib/harness";
import { problemText } from "#/lib/problem";
import { useQuotaAccountNames } from "#/lib/quota-account-names";
import { SNOOZE_DURATIONS, snoozeEnd } from "#/lib/snooze";
import { DAY_MS } from "#/lib/time-range";
import {
  hasAccountAlert,
  itemDetail,
  itemStatus,
  rawItemDetail,
  sentenceCase,
  sessionLabel,
  subjectLabel,
} from "#/lib/inbox";
import { SEVERITY_LABELS } from "#/lib/monitor-rows";

interface InboxItemSheetProps {
  item: InboxItemOutput;
  finalFocus?: RefObject<HTMLDivElement | null>;
  /** Keep the list's disambiguated labels when opened from Firing. */
  accountNames?: AccountDisplayNames;
  /** When the inbox was fetched, which the item's age is measured at. */
  nowMs: number;
  /**
   * `false` beside a list the page keeps usable; `trap-focus` where the panel covers content, so
   * Tab can't move the focus under it.
   */
  modal: false | "trap-focus";
  onClose: () => void;
}

/**
 * One inbox item beside the list: what it is, the session it happened in, and its actions:
 * Acknowledge for an open alert, Mute for each of its subjects, and Open session.
 */
export function InboxItemSheet({
  item,
  finalFocus,
  accountNames: listNames,
  nowMs,
  modal,
  onClose,
}: InboxItemSheetProps) {
  const queryClient = useQueryClient();
  // Each action returns the refetch, so the button stays pending until the inbox shows it; a mute
  // also refetches the mutes, which Monitors lists beside its Firing panel.
  const refetching = (queryKeys: readonly QueryKey[]) => ({
    mutation: {
      onSuccess: () =>
        Promise.all(queryKeys.map((queryKey) => queryClient.invalidateQueries({ queryKey }))),
    },
  });
  const acknowledge = useAcknowledge(refetching([getInboxQueryKey()]));
  const withdraw = useWithdrawAcknowledgement(refetching([getInboxQueryKey()]));
  const mute = useMute(refetching([getInboxQueryKey(), getListMutesQueryKey()]));
  const unmute = useUnmute(refetching([getInboxQueryKey(), getListMutesQueryKey()]));
  const snooze = useSnoozeWait();
  const failed = [acknowledge, withdraw, mute, unmute, snooze].find((action) => action.isError);
  const status = itemStatus(item);
  const isOpenAlert = item.detail.kind === "alert" && item.resolved_at === null;
  const hints = useQuotaAccountNames({
    isEnabled: listNames === undefined && hasAccountAlert(item),
  });
  const accountNames = listNames ?? hints;

  // `mutedUntil` is null for a mute for good.
  const handleMute = (subject: InboxSubjectOutput, mutedUntil: string | null) => {
    // The mutation's own state shows a failure under the actions.
    mute.mutate({
      data: {
        subject,
        muted_until: mutedUntil,
      },
    });
  };

  return (
    <Sheet
      open
      modal={modal}
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      {/* Beside the list, as a 520px panel under the top bar (460px under 1360px); under 1100px it
          covers the page below the top bar. */}
      <SheetContent
        finalFocus={finalFocus}
        frame="panel"
        className="data-[side=right]:top-11 data-[side=right]:h-auto data-[side=right]:max-h-none min-[1101px]:data-[side=right]:top-15 min-[1101px]:data-[side=right]:right-6 min-[1101px]:data-[side=right]:bottom-auto min-[1101px]:data-[side=right]:w-115 min-[1361px]:data-[side=right]:w-130"
      >
        <div className="flex min-h-12 shrink-0 items-center gap-2 border-b border-line py-2 pr-11 pl-4">
          {item.detail.kind === "wait" ? (
            <HourglassIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
          ) : (
            <BellRingIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
          )}
          <div className="min-w-0 flex-1">
            <SheetTitle weight="medium">{sourceName(item)}</SheetTitle>
          </div>
          {isOpenAlert &&
            (item.acknowledged_at === null ? (
              <Button
                size="sm"
                loading={acknowledge.isPending}
                onClick={() => acknowledge.mutate({ data: { fingerprint: item.fingerprint } })}
              >
                <CheckIcon aria-hidden="true" />
                <span className="max-sm:sr-only">Acknowledge</span>
              </Button>
            ) : (
              <Button
                size="sm"
                loading={withdraw.isPending}
                onClick={() => withdraw.mutate({ params: { fingerprint: item.fingerprint } })}
              >
                Withdraw acknowledgement
              </Button>
            ))}
          {item.detail.kind === "wait" && item.resolved_at === null && (
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button size="sm" loading={snooze.isPending}>
                    {snooze.isSuccess && snooze.variables.data.id === item.id
                      ? "Snoozed"
                      : "Snooze"}
                  </Button>
                }
              />
              <DropdownMenuContent align="start">
                <DropdownMenuGroup>
                  <DropdownMenuLabel>This wait</DropdownMenuLabel>
                  {[1, 24].map((hours) => (
                    <DropdownMenuItem
                      key={hours}
                      onClick={() => snooze.mutate({ data: { id: item.id, hours } })}
                    >
                      {hours === 1 ? "For an hour" : "For a day"}
                    </DropdownMenuItem>
                  ))}
                </DropdownMenuGroup>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
          {item.mute === null ? (
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button size="sm" loading={mute.isPending}>
                    <BellOffIcon aria-hidden="true" />
                    <span className="max-sm:sr-only">Mute</span>
                  </Button>
                }
              />
              <DropdownMenuContent align="start">
                {item.subjects.map((subject, index) => (
                  <DropdownMenuGroup key={`${subject.kind}:${subject.id}`}>
                    {index > 0 && <DropdownMenuSeparator />}
                    <DropdownMenuLabel>{sentenceCase(subjectPhrase(subject))}</DropdownMenuLabel>
                    {SNOOZE_DURATIONS.map(({ label, durationMs }) => (
                      <DropdownMenuItem
                        key={label}
                        onClick={() => {
                          handleMute(subject, snoozeEnd(durationMs));
                        }}
                      >
                        {`For ${label}`}
                      </DropdownMenuItem>
                    ))}
                    <DropdownMenuItem
                      onClick={() => {
                        handleMute(subject, null);
                      }}
                    >
                      For good
                    </DropdownMenuItem>
                  </DropdownMenuGroup>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
          ) : (
            <Button
              size="sm"
              loading={unmute.isPending}
              onClick={() => {
                if (item.mute !== null) unmute.mutate({ params: item.mute.subject });
              }}
            >
              Unmute {subjectPhrase(item.mute.subject)}
            </Button>
          )}
          {item.session !== null && hasSessionPage(item.session) && (
            <Tooltip>
              <TooltipTrigger
                render={
                  <Button
                    size="icon-sm"
                    variant="ghost"
                    aria-label="Open session"
                    nativeButton={false}
                    render={
                      <Link to="/sessions/$sessionId" params={{ sessionId: item.session.id }} />
                    }
                  />
                }
              >
                <SquareArrowOutUpRightIcon aria-hidden="true" />
              </TooltipTrigger>
              <TooltipContent>Open session</TooltipContent>
            </Tooltip>
          )}
        </div>
        <div className="flex flex-col gap-1 px-4 py-3">
          <div className="flex items-center gap-3">
            <span className="shrink-0">
              <Status level={status.level} label={status.label} icon={status.icon} size="xs" />
            </span>
            <p className="min-w-0 flex-1 text-base font-medium wrap-anywhere">{item.title}</p>
            {item.detail.kind === "alert" && "severity" in item.detail.alert.state && (
              <Badge variant={item.detail.alert.state.severity}>
                {SEVERITY_LABELS[item.detail.alert.state.severity]}
              </Badge>
            )}
          </div>
          <SessionMeta item={item} accountNames={accountNames} />
        </div>
        {failed !== undefined && (
          <p role="alert" className="px-4 pb-3 text-xs">
            <Status
              level="critical"
              label={`Couldn't save: ${problemText(failed.error.info) ?? "the scry API didn't answer"}`}
            />
          </p>
        )}
        <Section
          title="Item"
          body="flush"
          {...(item.detail.kind === "alert" && {
            actions: (
              <Link
                to="/monitors/$monitorId/edit"
                params={{ monitorId: item.detail.alert.monitor_id }}
                className={buttonVariants({ size: "sm", variant: "ghost" })}
              >
                <PencilIcon aria-hidden="true" />
                Edit monitor
              </Link>
            ),
          })}
        >
          <FactGrid facts={itemFacts(item, nowMs, accountNames)} columns={2} />
        </Section>
        {item.session !== null && (
          <Section title="Session" body="flush">
            <FactGrid
              columns={2}
              facts={[
                {
                  label: "Title",
                  value: (
                    <SessionName isPrompt={item.session.first_prompt !== null}>
                      {sessionLabel(item)}
                    </SessionName>
                  ),
                },
                {
                  label: "Harness",
                  value:
                    item.session.harness === null ? NO_VALUE : harnessName(item.session.harness),
                },
                { label: "Folder", value: item.session.cwd ?? NO_VALUE, isData: true },
                { label: "Branch", value: item.session.git_branch ?? NO_VALUE, isData: true },
              ]}
            />
          </Section>
        )}
      </SheetContent>
    </Sheet>
  );
}

/** Where an item comes from, as the sheet's title names it. */
function sourceName(item: InboxItemOutput): string {
  const { detail } = item;
  if (detail.kind === "alert") return `Monitor: ${detail.alert.name}`;
  return item.title;
}

/** Whether the session has a page to open: one with no harness is an id scry holds no row for. */
function hasSessionPage(session: InboxSessionOutput): boolean {
  return session.harness !== null;
}

/** The line under the title: the harness, then the session's folder, branch and title. */
function SessionMeta({
  item,
  accountNames,
}: {
  item: InboxItemOutput;
  accountNames: AccountDisplayNames;
}) {
  const { session, detail } = item;
  const harness = detail.kind === "wait" ? detail.harness : session?.harness;
  const group = detail.kind === "alert" ? itemDetail(item, { accountNames }) : "";
  const rawGroup = detail.kind === "alert" ? rawItemDetail(item) : "";
  if (harness === undefined && session === null && group === "") return null;
  return (
    <p className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
      {harness !== undefined &&
        harness !== null &&
        (isHarness(harness) ? (
          <span className="text-foreground">
            <HarnessBadge harness={harness} />
          </span>
        ) : (
          <span className="text-foreground">{harnessName(harness)}</span>
        ))}
      {session?.cwd !== null && session?.cwd !== undefined && (
        <span className="text-foreground">{folderName(session.cwd)}</span>
      )}
      {session?.git_branch !== null && session?.git_branch !== undefined && (
        <span className="font-mono">{session.git_branch}</span>
      )}
      {session !== null &&
        (hasSessionPage(session) ? (
          <Link
            to="/sessions/$sessionId"
            params={{ sessionId: session.id }}
            className="min-w-0 truncate text-foreground hover:underline"
          >
            <SessionName isPrompt={session.first_prompt !== null}>{sessionLabel(item)}</SessionName>
          </Link>
        ) : (
          <span className="min-w-0 truncate text-foreground">{sessionLabel(item)}</span>
        ))}
      {group !== "" && (
        <span
          className={
            rawGroup === group
              ? "min-w-0 font-mono wrap-anywhere whitespace-normal text-foreground"
              : "min-w-0 wrap-anywhere whitespace-normal text-foreground"
          }
        >
          {group}
        </span>
      )}
    </p>
  );
}

/** A subject as an action names it after "Mute" or "Unmute": "this session", "tool Bash". */
function subjectPhrase(subject: InboxSubjectOutput): string {
  const { noun, name } = subjectLabel(subject);
  return name === null ? `this ${noun}` : `${noun} ${name}`;
}

/** What the item is, as label-over-value facts: a wait's call, or an alert's monitor and state. */
function itemFacts(
  item: InboxItemOutput,
  nowMs: number,
  accountNames: AccountDisplayNames,
): Fact[] {
  const moment = (iso: string) => formatAxisMoment(Date.parse(iso), 7 * DAY_MS);
  const opened: Fact[] = [
    { label: "Opened", value: moment(item.opened_at), isData: true },
    {
      label: item.resolved_at === null ? "Open for" : "Resolved",
      value:
        item.resolved_at === null
          ? formatDuration(Math.max(0, nowMs - Date.parse(item.opened_at)))
          : moment(item.resolved_at),
      isData: true,
    },
  ];
  const marks: Fact[] = [
    ...(item.acknowledged_at === null
      ? []
      : [{ label: "Acknowledged", value: moment(item.acknowledged_at), isData: true }]),
    ...(item.mute === null
      ? []
      : [
          {
            label: "Muted until",
            value:
              item.mute.muted_until === null
                ? "For good"
                : formatClockTime(Date.parse(item.mute.muted_until)),
            isData: true,
          },
        ]),
  ];
  const { detail } = item;
  switch (detail.kind) {
    case "wait":
      return [
        {
          label: detail.question != null ? "Question" : "Reason",
          value: detail.question ?? item.title,
        },
        { label: "Harness", value: harnessName(detail.harness) },
        { label: "Tool", value: detail.tool ?? NO_VALUE, isData: true },
        { label: "MCP server", value: detail.mcp_server ?? NO_VALUE, isData: true },
        ...opened,
        ...marks,
      ];
    case "alert": {
      const { alert } = detail;
      const group = itemDetail(item, { accountNames });
      const rawGroup = rawItemDetail(item);
      return [
        {
          label: "Monitor",
          value: (
            <Link
              to="/monitors/$monitorId"
              params={{ monitorId: alert.monitor_id }}
              className="truncate hover:underline"
            >
              {alert.name}
            </Link>
          ),
        },
        { label: "Severity", value: severityLabel(alert.state) },
        {
          label: "Group",
          value: <span className="min-w-0 wrap-anywhere whitespace-normal">{group}</span>,
          isData: true,
        },
        ...(rawGroup === group
          ? []
          : [
              {
                label: "Raw group",
                value: (
                  <span className="min-w-0 font-mono wrap-anywhere whitespace-normal">
                    {rawGroup}
                  </span>
                ),
                isData: true,
              },
            ]),
        ...opened,
        ...marks,
      ];
    }
    default: {
      const unknown: never = detail;
      throw new Error(`unhandled inbox detail ${JSON.stringify(unknown)}`);
    }
  }
}

/** How a severity reads. */
/** An alert's severity in words; a dash for a monitor-wide state, which has none. */
function severityLabel(state: AlertStateOutput): string {
  switch (state.kind) {
    case "pending":
    case "firing":
    case "resolved":
      return SEVERITY_LABELS[state.severity];
    case "ok":
    case "waiting":
    case "snoozed":
    case "disabled":
      return NO_VALUE;
    default: {
      const unknown: never = state;
      throw new Error(`unhandled alert state ${JSON.stringify(unknown)}`);
    }
  }
}
