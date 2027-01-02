import {
  useAddDestination,
  getGetNotificationsQueryKey,
  useDeleteNotifications,
  useGetNotifications,
  usePutNotifications,
  useTestNotifications,
} from "@scry/api/endpoints/notifications/notifications";
import { NotificationAlerts, NotificationFormat } from "@scry/api/model";
import type { NotificationSettingsOutput } from "@scry/api/model";
import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useId, useState } from "react";
import type { FormEvent } from "react";
import { SettingRow } from "#/components/shell/setting-row";
import { Button } from "#/components/ui/button";
import { Switch } from "#/components/ui/switch";
import { FieldError } from "#/components/ui/field";
import { Input } from "#/components/ui/input";
import { PanelError } from "#/components/ui/panel-error";
import { SkeletonRows } from "#/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { problemFieldErrors } from "#/lib/problem";
import { failedPanel } from "#/lib/refresh-failure";
import { Moment } from "./moment";
import { guessedFormat } from "./notification-format";

import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "#/components/ui/dialog";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { SERVICES, destinationName } from "#/lib/notification-destination";
import SendIcon from "lucide-react/icons/send";
import PencilIcon from "lucide-react/icons/pencil";
import TrashIcon from "lucide-react/icons/trash-2";
import AlertIcon from "lucide-react/icons/circle-alert";
import { cn } from "cn";

const NTFY_EXAMPLE = new URL("https://ntfy.sh/your-topic");
const LEVELS = { none: "None", critical: "Critical only", all: "All" } as const satisfies Record<
  NotificationAlerts,
  string
>;
type Field = "wait_seconds" | "address" | "alerts" | "name" | "form";
const FIELDS: ReadonlyMap<string, Field> = new Map([
  ["address", "address"],
  ["wait_seconds", "wait_seconds"],
  ["alerts", "alerts"],
  ["name", "name"],
]);

/** Each destination is edited in place. A saved address never enters the form. */
export function NotificationsSettings() {
  const query = useGetNotifications();
  const [editing, setEditing] = useState<string | null>(null);
  const add = useRef<HTMLButtonElement>(null);
  const close = () => {
    setEditing(null);
    requestAnimationFrame(() => add.current?.focus());
  };
  if (query.status === "pending") return <SkeletonRows rows={4} />;
  if (query.status === "error") return <PanelError {...failedPanel(query)} />;
  const rows = query.data.data.destinations;
  const saved = rows.find((row) => row.destination_id === editing);
  return (
    <div className="@container/destinations">
      {query.data.data.delivery_error != null && (
        <p role="alert" className="bg-critical-tint px-5 py-3 text-critical">
          {query.data.data.delivery_error}
        </p>
      )}
      <SettingRow
        title="Destinations"
        description="Where to send alerts and requests for your attention."
      >
        <Button
          ref={add}
          className="max-sm:h-11"
          onClick={() => setEditing("new")}
          disabled={editing !== null}
        >
          Add destination
        </Button>
      </SettingRow>
      {rows.length === 0 ? (
        <p className="px-5 pb-3 text-xs text-muted-foreground">
          No destinations, so alerts show only in scry.
        </p>
      ) : (
        <div className="grid grid-cols-setting-row @2xl/destinations:grid-cols-destinations">
          <div className="col-span-full hidden grid-cols-subgrid bg-title-row px-5 py-2 text-xs text-muted-foreground @2xl/destinations:grid">
            <span>Destination</span>
            <span className="px-3">Sends</span>
            <span className="px-3">Last message</span>
          </div>
          {rows.map((row) => (
            <Destination
              key={row.destination_id}
              row={row}
              disabled={editing !== null}
              onEdit={() => setEditing(row.destination_id)}
              onRemove={close}
            />
          ))}
        </div>
      )}
      {editing !== null && (editing === "new" || saved !== undefined) && (
        <NotificationsForm
          origin={
            query.data.data.app_url ??
            (/\.[^.]+\.ts\.net$/u.test(globalThis.location.hostname)
              ? globalThis.location.origin
              : null)
          }
          key={editing}
          saved={saved ?? null}
          onClose={close}
        />
      )}
    </div>
  );
}

function sends(row: NotificationSettingsOutput): string {
  if (row.alerts === "none") return row.sends_waits ? "Waiting agents" : "Paused";
  const alerts = row.alerts === "all" ? "All alerts" : "Critical alerts";
  return row.sends_waits ? `${alerts}, waiting agents` : alerts;
}

function Destination({
  row,
  disabled,
  onEdit,
  onRemove,
}: {
  row: NotificationSettingsOutput;
  disabled: boolean;
  onEdit: () => void;
  onRemove: () => void;
}) {
  const [confirm, setConfirm] = useState(false);
  const client = useQueryClient();
  const refresh = () => client.invalidateQueries({ queryKey: getGetNotificationsQueryKey() });
  const remove = useDeleteNotifications({
    mutation: {
      onSuccess: () => {
        onRemove();
        return refresh();
      },
    },
  });
  const test = useTestNotifications({ mutation: { onSuccess: refresh } });
  const name = destinationName(row);
  const delivery = row.last_delivery;
  const failure = delivery?.error;
  const actions = [
    {
      label: `Send a test to ${name}`,
      Icon: SendIcon,
      run: () =>
        test.mutate({
          data: { address: null, destination_id: row.destination_id, format: row.format },
        }),
    },
    { label: `Change ${name}`, Icon: PencilIcon, run: onEdit },
    { label: `Remove ${name}`, Icon: TrashIcon, run: () => setConfirm(true) },
  ];
  return (
    <div
      className={cn(
        "col-span-full grid grid-cols-subgrid items-center gap-y-1 border-t border-line px-5 py-3",
        failure != null && "border-l-2 border-l-critical bg-critical-tint pl-4.5",
      )}
    >
      <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 wrap-anywhere">
        <span className="font-medium">{name}</span>
        <span className="hidden text-xs text-muted-foreground @2xl/destinations:inline">
          {row.host}
        </span>
      </div>
      <span className="col-span-full text-xs wrap-anywhere text-muted-foreground @2xl/destinations:hidden">
        {row.host}
      </span>
      <span className="text-xs @2xl/destinations:px-3">{sends(row)}</span>
      <span
        className={cn(
          "flex flex-wrap items-center justify-end gap-1 text-xs @2xl/destinations:justify-start @2xl/destinations:px-3",
          failure != null ? "text-critical" : "text-muted-foreground",
        )}
      >
        {delivery === null ? (
          "None yet"
        ) : (
          <>
            {failure != null && <AlertIcon aria-hidden="true" className="size-3.5" />}
            {failure != null ? "Failed" : "Sent"} <Moment value={delivery.attempted_at} />
          </>
        )}
      </span>
      <div className="col-start-2 row-start-1 -mr-2 flex justify-end @2xl/destinations:col-start-4">
        {actions.map(({ label, Icon, run }) => (
          <Tooltip key={label}>
            <TooltipTrigger
              render={
                <Button
                  size="icon"
                  variant="ghost"
                  aria-label={label}
                  className="@max-2xl/destinations:size-11 pointer-coarse:size-11"
                  disabled={disabled || test.isPending}
                  onClick={run}
                />
              }
            >
              <Icon aria-hidden="true" />
            </TooltipTrigger>
            <TooltipContent>{label}</TooltipContent>
          </Tooltip>
        ))}
      </div>
      {failure != null && <p className="col-span-full text-xs text-critical">{failure}</p>}
      {test.isError && (
        <p className="col-span-full text-critical">Couldn’t send a test. Try again.</p>
      )}
      {test.data?.data.error === null &&
        delivery?.attempted_at === test.data.data.attempted_at &&
        failure === null && (
          <output className="col-span-full text-xs">Sent. Check that it showed up.</output>
        )}
      <Dialog open={confirm} onOpenChange={setConfirm}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Remove {name}?</DialogTitle>
            <DialogDescription>
              scry stops sending to it and forgets its address. Unsent messages go with it. This
              can&apos;t be undone.
            </DialogDescription>
          </DialogHeader>
          {remove.isError && <FieldError>Couldn’t remove {name}. Try again.</FieldError>}
          <DialogFooter>
            <Button onClick={() => setConfirm(false)}>Cancel</Button>
            <Button
              variant="primary"
              loading={remove.isPending}
              onClick={() => remove.mutate({ destinationId: row.destination_id })}
            >
              Remove
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function NotificationsForm({
  origin,
  saved,
  onClose,
}: {
  origin: string | null;
  saved: NotificationSettingsOutput | null;
  onClose: () => void;
}) {
  const [typed, setTyped] = useState("");
  const [picked, setPicked] = useState<NotificationFormat>();
  const [name, setName] = useState(saved?.name ?? "");
  const [alerts, setAlerts] = useState<NotificationAlerts>(saved?.alerts ?? "all");
  const [seconds, setSeconds] = useState(String(saved?.wait_seconds ?? 3));
  const [question, setQuestion] = useState(saved?.include_question ?? false);
  const [waiting, setWaiting] = useState(saved?.sends_waits ?? true);
  const [errors, setErrors] = useState<ReadonlyMap<Field, string>>(new Map());
  const field = useRef<HTMLInputElement>(null);
  const group = useRef<HTMLDivElement>(null);
  const id = useId();
  useEffect(() => {
    field.current?.focus();
  }, []);
  const address = typed.trim() || null;
  const format = picked ?? (address === null ? (saved?.format ?? "ntfy") : guessedFormat(address));
  const client = useQueryClient();
  const refresh = () => client.invalidateQueries({ queryKey: getGetNotificationsQueryKey() });
  const onError = (failure: { info?: unknown }) => {
    const messages = problemFieldErrors(failure.info, { fields: FIELDS, form: "form" });
    setErrors(messages);
    requestAnimationFrame(() => {
      if (messages.has("address")) field.current?.focus();
      else if (messages.has("alerts")) group.current?.querySelector("button")?.focus();
    });
  };
  const mutation = {
    gcTime: 0,
    onSuccess: () => {
      if (field.current) field.current.value = "";
      onClose();
      return refresh();
    },
    onError,
  };
  const add = useAddDestination({ mutation });
  const edit = usePutNotifications({ mutation });
  const test = useTestNotifications({ mutation: { gcTime: 0, onSuccess: refresh, onError } });
  const busy = add.isPending || edit.isPending || test.isPending;
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const delay = Number(seconds);
    if (waiting && (seconds === "" || !Number.isInteger(delay) || delay < 0 || delay > 86400)) {
      setErrors(new Map([["wait_seconds", "Enter a whole number from 0 to 86400."]]));
      return;
    }
    const data = {
      address,
      name,
      format,
      alerts,
      sends_waits: waiting,
      wait_seconds: waiting ? delay : (saved?.wait_seconds ?? 3),
      include_question: waiting && question,
    };
    if (saved === null) add.mutate({ data });
    else edit.mutate({ destinationId: saved.destination_id, data });
  };
  const title = saved === null ? "Add a destination" : `Change ${destinationName(saved)}`;
  useEffect(() => {
    const cancel = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) onClose();
    };
    document.addEventListener("keydown", cancel);
    return () => document.removeEventListener("keydown", cancel);
  }, [busy, onClose]);
  const ntfyHelp =
    address !== null && URL.canParse(address) && new URL(address).hostname === NTFY_EXAMPLE.hostname
      ? "Anyone who knows the topic’s name can read it, so pick one that’s hard to guess."
      : "For a protected topic, put its token in the address: https://:TOKEN@ntfy.example.com/topic";
  const help = format === "ntfy" ? ntfyHelp : "Picked from the address. Change it if it’s wrong.";
  return (
    <form
      noValidate
      onSubmit={handleSubmit}
      aria-label={title}
      onChange={() => {
        setErrors(new Map());
        test.reset();
      }}
      className="border-t border-border"
    >
      <h3 className="bg-title-row px-5 py-2 font-medium">{title}</h3>
      <SettingRow
        title="Address"
        description={
          saved === null
            ? "An ntfy topic, a Slack or Discord webhook, or any address that takes JSON."
            : "Paste another address to replace it. scry never shows the saved one."
        }
      >
        <Input
          ref={field}
          type="url"
          aria-label="Address"
          aria-invalid={errors.has("address")}
          aria-describedby={errors.has("address") ? `${id}-address` : undefined}
          autoComplete="off"
          spellCheck={false}
          placeholder={saved === null ? NTFY_EXAMPLE.href : `Saved, on ${saved.host}`}
          disabled={busy}
          value={typed}
          onChange={(event) => {
            setTyped(event.target.value);
            setQuestion(false);
            setPicked(undefined);
          }}
          className="w-80 max-w-full max-sm:h-11"
        />
        {errors.has("address") && (
          <FieldError id={`${id}-address`}>{errors.get("address")}</FieldError>
        )}
      </SettingRow>
      <SettingRow title="Service" description={help}>
        <ToggleGroup
          variant="segmented"
          className="flex-wrap"
          aria-label="Service"
          disabled={busy}
          value={[format]}
          onValueChange={([value]) => {
            const choice = NotificationFormat.safeParse(value);
            if (choice.success) {
              setPicked(choice.data);
              test.reset();
            }
          }}
        >
          {NotificationFormat.options.map((service) => (
            <ToggleGroupItem key={service} value={service} className="max-sm:h-11">
              {SERVICES[service]}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      </SettingRow>
      <SettingRow title="Name" description="Optional. Tells two destinations apart.">
        <Input
          aria-label="Name"
          placeholder={SERVICES[format]}
          maxLength={100}
          value={name}
          disabled={busy}
          onChange={(event) => setName(event.target.value)}
          className="w-80 max-w-full max-sm:h-11"
        />
        {errors.has("name") && <FieldError>{errors.get("name")}</FieldError>}
      </SettingRow>
      <SettingRow title="Alerts" description="When they fire and when they resolve.">
        <div ref={group}>
          <ToggleGroup
            aria-label="Alerts"
            aria-describedby={errors.has("alerts") ? `${id}-alerts` : undefined}
            variant="segmented"
            disabled={busy}
            value={[alerts]}
            onValueChange={([value]) => {
              const choice = NotificationAlerts.safeParse(value);
              if (choice.success) {
                setAlerts(choice.data);
                setErrors(new Map());
              }
            }}
          >
            {NotificationAlerts.options.map((level) => (
              <ToggleGroupItem key={level} value={level} className="max-sm:h-11">
                {LEVELS[level]}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
          {errors.has("alerts") && (
            <FieldError id={`${id}-alerts`}>{errors.get("alerts")}</FieldError>
          )}
        </div>
      </SettingRow>
      <SettingRow
        title="Waiting agents"
        description="Send a message when an agent needs approval or an answer."
      >
        <Switch
          aria-label="Waiting agents"
          checked={waiting}
          disabled={busy}
          onCheckedChange={setWaiting}
        />
      </SettingRow>
      {waiting && (
        <>
          <SettingRow title="Wait before sending" description="Skip prompts you answer sooner.">
            <label className="flex items-center gap-2 text-xs">
              <Input
                type="number"
                min={0}
                max={86400}
                aria-label="Wait in seconds"
                value={seconds}
                disabled={busy}
                aria-invalid={errors.has("wait_seconds")}
                className="w-24 max-sm:h-11"
                onChange={(event) => setSeconds(event.target.value)}
              />
              seconds
            </label>
            {errors.has("wait_seconds") && <FieldError>{errors.get("wait_seconds")}</FieldError>}
          </SettingRow>
          <SettingRow
            title="Include the question"
            description="Anyone who gets the message can read it."
          >
            <Switch
              aria-label="Include the question"
              checked={question}
              onCheckedChange={setQuestion}
              disabled={busy}
            />
          </SettingRow>
          <div className="border-t border-line px-5 py-3">
            <p className="text-xs text-muted-foreground">Preview</p>
            <div
              className="mt-1 max-w-180 rounded-sm border border-border px-3 py-2 text-xs"
              aria-live="polite"
            >
              <p className="font-medium">Claude Code is waiting for you</p>
              <p>Waited {seconds || "0"} s for an answer</p>
              {question && <p>Which branch should I use?</p>}
            </div>
          </div>
        </>
      )}
      <div className="border-t border-line px-5 py-3 text-xs/5 text-muted-foreground">
        <p>Only new alerts and waits are sent.</p>
        <p>Messages include monitor names as written.</p>
        <p>
          {origin === null
            ? "No link. Set up Tailscale Serve to open scry on other devices."
            : `Links open scry at ${origin}.`}
        </p>
        <div className="mt-3 flex max-w-180 flex-wrap items-center justify-end gap-2">
          <output
            className={cn(
              "min-w-0 flex-1 basis-64",
              (test.data?.data.error != null || errors.has("form")) && "text-critical",
            )}
          >
            {errors.get("form") ??
              (test.data &&
                (test.data.data.error === null
                  ? "Sent. Check that it showed up."
                  : test.data.data.error))}
          </output>
          <div className="flex gap-1.5 max-sm:[&_button]:h-11">
            <Button variant="ghost" disabled={busy} onClick={onClose}>
              Cancel
            </Button>
            <Button
              disabled={busy}
              loading={test.isPending}
              onClick={() =>
                test.mutate({
                  data: { address, format, destination_id: saved?.destination_id ?? null },
                })
              }
            >
              Send a test
            </Button>
            <Button
              type="submit"
              variant="primary"
              disabled={busy}
              loading={add.isPending || edit.isPending}
            >
              Save
            </Button>
          </div>
        </div>
      </div>
    </form>
  );
}
