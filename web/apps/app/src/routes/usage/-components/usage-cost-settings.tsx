import {
  getCreatePersonMutationKey,
  getGetSharedAccountsQueryKey,
  getListPeopleQueryKey,
  getPutPersonMutationKey,
  useCreatePerson,
  useDeletePerson,
  useGetSharedAccounts,
  useListPeople,
  usePutPerson,
  usePutSharedAccounts,
} from "@scry/api/endpoints/usage-cost/usage-cost";
import { IdentityKind } from "@scry/api/model";
import type { Identity, PersonOutput } from "@scry/api/model";
import { noop, useIsMutating, useQueryClient } from "@tanstack/react-query";
import CircleXIcon from "lucide-react/icons/circle-x";
import PencilIcon from "lucide-react/icons/pencil";
import PlusIcon from "lucide-react/icons/plus";
import Trash2Icon from "lucide-react/icons/trash-2";
import XIcon from "lucide-react/icons/x";
import { Fragment, useId, useLayoutEffect, useRef, useState } from "react";
import type { FormEvent, Ref } from "react";
import { formatClockTime } from "#/components/charts/format";
import { SettingRow } from "#/components/shell/setting-row";
import { Button } from "#/components/ui/button";
import { FieldError } from "#/components/ui/field";
import { Input } from "#/components/ui/input";
import { Label } from "#/components/ui/label";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton, SkeletonRows } from "#/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { TruncatedText } from "#/components/ui/truncated-text";
import { RefreshWarning } from "#/components/refresh-warning";
import { useIsPhone } from "#/lib/breakpoints";
import { describeError, problemFieldErrors, problemText } from "#/lib/problem";
import { failedPanel } from "#/lib/refresh-failure";
import { personRequest, withIdentity } from "./settings-form";
import type { PersonDraft, PersonField } from "./settings-form";

const IDENTITY_KIND_NAMES = {
  email: "Email",
  host: "Host",
  account: "Account",
  scry_person: "scry.person",
} as const satisfies Record<IdentityKind, string>;

/**
 * Why a setting couldn't load, with a retry and, after a failed refresh, when the data still shown
 * is from.
 */
function LoadError({
  what,
  error,
  lastGoodTime,
  onRetry,
}: {
  /** What failed to load, as its setting is titled, such as "Shared accounts". */
  what: string;
  /** The failed request's error, whose raw detail waits in the tooltip. */
  error: unknown;
  /** When the data still shown was fetched, formatted for the reader, or null when none loaded. */
  lastGoodTime: string | null;
  onRetry: () => void;
}) {
  const { message, detail } = describeError(error);
  // With data still shown, a failed refresh is a caveat: the warning icon before the control.
  if (lastGoodTime !== null) {
    return (
      <RefreshWarning failure={{ message: `${what} didn't refresh.`, lastGoodTime, onRetry }} />
    );
  }
  // The error row's parts on one centre line, inside the setting's control slot.
  return (
    <div role="alert" className="flex items-center gap-2 text-xs">
      <CircleXIcon aria-hidden="true" className="size-3.5 shrink-0 text-critical" />
      <p>{what} didn&apos;t load.</p>
      <InfoTip label="Error details">
        <p className="wrap-anywhere">{[message, detail].filter(Boolean).join(" ")}</p>
      </InfoTip>
      <Button onClick={onRetry}>Retry</Button>
    </div>
  );
}

/** A person being added (`personId` null) or changed, as its form holds them. */
interface PersonEdit extends PersonDraft {
  readonly personId: string | null;
}

const NEW_PERSON: PersonEdit = { personId: null, name: "", identities: [] };

/** The 422 field of the person form's listed identity at `index`. */
function identityField(index: number): PersonField {
  return `identities/${index}/identity`;
}

/** Whether two identities are the same kind and value. */
function isSameIdentity(left: Identity, right: Identity): boolean {
  return left.identity_kind === right.identity_kind && left.identity === right.identity;
}

/**
 * The form that adds or changes one person: their name and identities. An identity another person
 * holds moves to this one on save, which is how two people merge. Its fields wait while a save
 * runs, which closes the form.
 */
function PersonForm({
  edit,
  nameRef,
  people,
  onChange,
  onDone,
}: {
  edit: PersonEdit;
  nameRef: Ref<HTMLInputElement>;
  /** Everyone, to name the person an identity moves from; null when their latest load failed. */
  people: readonly PersonOutput[] | null;
  onChange: (edit: PersonEdit) => void;
  onDone: () => void;
}) {
  const queryClient = useQueryClient();
  // A save can move an identity out of another person or out of the shared accounts.
  const mutation = {
    onSuccess: () =>
      Promise.all([
        queryClient.invalidateQueries({ queryKey: getListPeopleQueryKey() }),
        queryClient.invalidateQueries({ queryKey: getGetSharedAccountsQueryKey() }),
      ]),
  };
  const create = useCreatePerson({ mutation });
  const replace = usePutPerson({ mutation });
  const isSaving = create.isPending || replace.isPending;
  // The identity being added: its kind and its value as typed.
  const [identityKind, setIdentityKind] = useState<IdentityKind>("email");
  const [identity, setIdentity] = useState("");
  const [errors, setErrors] = useState<ReadonlyMap<PersonField, string>>(new Map());
  const baseId = useId();
  const fieldId = (field: PersonField) => `${baseId}-${field}`;
  const errorId = (field: PersonField) => `${baseId}-${field}-error`;
  const fieldError = (field: PersonField) => {
    const message = errors.get(field);
    return message === undefined ? null : <FieldError id={errorId(field)}>{message}</FieldError>;
  };
  const invalidProps = (field: PersonField) =>
    errors.has(field) ? { "aria-invalid": true, "aria-describedby": errorId(field) } : {};
  const change = (patch: Partial<PersonDraft>) => {
    onChange({ ...edit, ...patch });
    setErrors(new Map());
  };
  const holderName = (listed: Identity) =>
    people?.find(
      (person) =>
        person.id !== edit.personId &&
        person.identities.some((held) => isSameIdentity(held, listed)),
    )?.name;

  // Adds the typed identity and clears the input, or shows why it can't be added; returns the
  // identities with it, or null when it can't be.
  const commitTypedIdentity = () => {
    const added = withIdentity(edit.identities, { identity_kind: identityKind, identity });
    if (added.outcome === "invalid") {
      setErrors(new Map([["identity", added.message]]));
      return null;
    }
    setIdentity("");
    return added.identities;
  };
  const handleAddIdentity = () => {
    const identities = commitTypedIdentity();
    if (identities !== null) change({ identities });
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    // An identity typed but not yet added is saved with the rest, rather than dropped.
    const identities = identity.trim() === "" ? edit.identities : commitTypedIdentity();
    if (identities === null) return;
    const draft = { ...edit, identities };
    onChange(draft);
    const outcome = personRequest(draft);
    if (outcome.outcome === "invalid") {
      setErrors(outcome.errors);
      return;
    }
    const fields = new Map<string, PersonField>([
      ["name", "name"],
      ...outcome.request.identities.map((_, index) => {
        const field = identityField(index);
        return [field, field] as const;
      }),
    ]);
    const callbacks = {
      onSuccess: onDone,
      onError: (failure: { info?: unknown }) =>
        setErrors(problemFieldErrors(failure.info, { fields, form: "form" })),
    };
    if (edit.personId === null) create.mutate({ data: outcome.request }, callbacks);
    else replace.mutate({ personId: edit.personId, data: outcome.request }, callbacks);
  };

  return (
    <form
      noValidate
      onSubmit={handleSubmit}
      aria-label={edit.personId === null ? "Add a person" : "Change a person"}
      className="flex flex-col gap-3 border-t border-line px-5 py-3"
    >
      <div className="flex flex-col gap-1">
        <Label htmlFor={fieldId("name")}>Name</Label>
        <Input
          id={fieldId("name")}
          ref={nameRef}
          disabled={isSaving}
          value={edit.name}
          onChange={(event) => change({ name: event.target.value })}
          className="sm:w-64"
          {...invalidProps("name")}
        />
        {fieldError("name")}
      </div>
      <div className="flex flex-col gap-1">
        <span className="text-xs font-medium">Identities</span>
        {edit.identities.length === 0 ? (
          <p className="text-xs text-muted-foreground">
            None yet: add an email, host, account or scry.person below
          </p>
        ) : (
          <ul aria-label="Identities" className="flex flex-col">
            {edit.identities.map((listed, index) => {
              const from = holderName(listed);
              return (
                <li key={`${listed.identity_kind}/${listed.identity}`} className="flex flex-col">
                  <div className="flex h-8 items-center gap-2 pointer-coarse:h-11">
                    <span className="w-20 shrink-0 text-xs text-muted-foreground">
                      {IDENTITY_KIND_NAMES[listed.identity_kind]}
                    </span>
                    <TruncatedText className="font-mono text-xs">{listed.identity}</TruncatedText>
                    {people === null ? (
                      <WarningTip message="People didn't load, so who this identity moves from is unknown." />
                    ) : (
                      from !== undefined && (
                        <span className="shrink-0 text-xs text-muted-foreground">
                          moves from {from}
                        </span>
                      )
                    )}
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label={`Remove ${listed.identity}`}
                      disabled={isSaving}
                      onClick={() =>
                        change({
                          identities: edit.identities.filter(
                            (other) => !isSameIdentity(other, listed),
                          ),
                        })
                      }
                      className="ml-auto"
                    >
                      <XIcon aria-hidden="true" />
                    </Button>
                  </div>
                  {fieldError(identityField(index))}
                </li>
              );
            })}
          </ul>
        )}
      </div>
      <div className="flex flex-col gap-1">
        <Label htmlFor={fieldId("identity")}>{IDENTITY_KIND_NAMES[identityKind]}</Label>
        <div className="flex flex-wrap items-center gap-1.5">
          <ToggleGroup
            variant="segmented"
            className="max-sm:grid max-sm:w-full max-sm:grid-cols-2"
            aria-label="Kind"
            disabled={isSaving}
            value={[identityKind]}
            onValueChange={([pressed]) => {
              const kind = IdentityKind.options.find((candidate) => candidate === pressed);
              if (kind !== undefined) setIdentityKind(kind);
            }}
          >
            {IdentityKind.options.map((kind) => (
              <ToggleGroupItem key={kind} value={kind} className="pointer-coarse:h-11">
                {IDENTITY_KIND_NAMES[kind]}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
          <Input
            id={fieldId("identity")}
            disabled={isSaving}
            value={identity}
            onChange={(event) => {
              setIdentity(event.target.value);
              setErrors(new Map());
            }}
            // Enter adds the identity; Save stays on its button.
            onKeyDown={(event) => {
              if (event.key !== "Enter") return;
              event.preventDefault();
              handleAddIdentity();
            }}
            className="min-w-0 flex-1 basis-40"
            {...invalidProps("identity")}
          />
          <Button type="button" disabled={isSaving} onClick={handleAddIdentity}>
            Add identity
          </Button>
        </div>
        {fieldError("identity")}
        <p className="text-xs text-muted-foreground">
          Adding an identity another person holds moves it here, merging them.
        </p>
      </div>
      {fieldError("form")}
      <div className="flex justify-end gap-1.5">
        <Button type="button" variant="ghost" onClick={onDone}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" loading={isSaving}>
          Save
        </Button>
      </div>
    </form>
  );
}

/** The kinds in muted text separate the identities when several share the line. */
function PersonIdentities({ person }: { person: PersonOutput }) {
  if (person.identities.length === 0) {
    return <span className="block text-xs text-muted-foreground">No identities</span>;
  }
  return (
    <TruncatedText className="max-w-160 text-xs">
      {person.identities.map((identity, index) => (
        <Fragment key={`${identity.identity_kind}:${identity.identity}`}>
          {index > 0 && <span className="text-fg-3"> · </span>}
          <span className="text-muted-foreground">
            {IDENTITY_KIND_NAMES[identity.identity_kind]}
          </span>{" "}
          {identity.identity}
        </Fragment>
      ))}
    </TruncatedText>
  );
}

/** The tenant's people, each with their name and identities, with add, change and remove. */
function PeopleSetting() {
  const isPhone = useIsPhone();
  const queryClient = useQueryClient();
  const people = useListPeople();
  const [edit, setEdit] = useState<PersonEdit | null>(null);
  const nameRef = useRef<HTMLInputElement>(null);
  const openerRef = useRef<HTMLElement>(null);
  const isEditing = edit !== null;
  // The form can open below a long list. Follow the edit there and return to the same row.
  useLayoutEffect(() => {
    if (isEditing) nameRef.current?.focus();
    else openerRef.current?.focus();
  }, [isEditing]);
  // Each removal that failed and why, by the person's id.
  const [removalErrors, setRemovalErrors] = useState<ReadonlyMap<string, string>>(new Map());
  // The people whose removal is under way, whose Remove button waits: a second request would answer
  // not found for a person the first already removed.
  const [removing, setRemoving] = useState<ReadonlySet<string>>(new Set());
  const forgetRemovalError = (personId: string) =>
    setRemovalErrors((current) => {
      const next = new Map(current);
      next.delete(personId);
      return next;
    });
  // The hook's own callbacks run for every removal; a call's own would run only for the latest,
  // so a removal overtaken by another would fail unsaid.
  const remove = useDeletePerson({
    mutation: {
      onSuccess: (_response, { personId }) => {
        forgetRemovalError(personId);
        return queryClient.invalidateQueries({ queryKey: getListPeopleQueryKey() });
      },
      onSettled: (_response, _failure, { personId }) =>
        setRemoving((current) => {
          const next = new Set(current);
          next.delete(personId);
          return next;
        }),
      onError: (failure, { personId }) =>
        setRemovalErrors((current) =>
          new Map(current).set(personId, problemText(failure.info) ?? "the scry API didn't answer"),
        ),
    },
  });
  const personName = (personId: string) =>
    people.data?.data.items.find((person) => person.id === personId)?.name ?? "Unknown person";

  const handleRemove = (personId: string) => {
    forgetRemovalError(personId);
    setRemoving((current) => new Set(current).add(personId));
    remove.mutate({ personId });
  };

  const peopleList = () => {
    if (people.status === "pending") {
      // The ruled table's header and a few people, where the loaded ones land.
      return (
        <div aria-hidden="true">
          <div className="head-rule h-8 border-t border-line" />
          <SkeletonRows rows={3} className="max-sm:[&>div]:h-12 pointer-coarse:[&>div]:h-11" />
        </div>
      );
    }
    // With no people loaded, the one error row stands in for the table at the panel's padding.
    const loadError = people.status === "error" && <PanelError {...failedPanel(people)} />;
    // A failed refresh keeps the people on screen, its error above them.
    if (people.data === undefined) return loadError;
    return (
      <>
        <Table variant="ruled">
          <TableHeader>
            <TableRow>
              <TableHead isFill={isPhone}>Person</TableHead>
              {!isPhone && <TableHead isFill>Identities</TableHead>}
              <TableHead>
                <span className="sr-only">Actions</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {people.data.data.items.map((person) => (
              <TableRow key={person.id}>
                <TableCell className="max-sm:h-12 pointer-coarse:h-11">
                  <TruncatedText className="max-w-64">{person.name}</TruncatedText>
                  {isPhone && <PersonIdentities person={person} />}
                </TableCell>
                {!isPhone && (
                  <TableCell>
                    <PersonIdentities person={person} />
                  </TableCell>
                )}
                <TableCell className="text-right">
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    className="pointer-coarse:mr-5"
                    aria-label={`Change ${person.name}`}
                    disabled={edit !== null}
                    onClick={(event) => {
                      openerRef.current = event.currentTarget;
                      setEdit({
                        personId: person.id,
                        name: person.name,
                        identities: person.identities,
                      });
                    }}
                  >
                    <PencilIcon aria-hidden="true" className="size-3.5" />
                  </Button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`Remove ${person.name}`}
                    disabled={removing.has(person.id)}
                    onClick={() => handleRemove(person.id)}
                    // The icon, not its hover box, ends on the section's 20px edge.
                    className="-mr-1.25"
                  >
                    <Trash2Icon aria-hidden="true" className="size-3.5" />
                  </Button>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
        {people.data.data.items.length === 0 && (
          <TableEmpty className="h-8 justify-start">No people yet</TableEmpty>
        )}
      </>
    );
  };

  return (
    <>
      <SettingRow
        title="People"
        description="Who each email, host, account and scry.person belongs to."
      >
        <span className="flex items-center gap-1.5">
          {/* A failed refresh keeps the people on screen, its caveat before the button. */}
          {people.status === "error" && people.data !== undefined && (
            <RefreshWarning
              failure={{ ...failedPanel(people), message: "People didn't refresh." }}
            />
          )}
          {/* The form names who each identity moves from, so it waits for the people. */}
          <Button
            onClick={(event) => {
              openerRef.current = event.currentTarget;
              setEdit(NEW_PERSON);
            }}
            disabled={edit !== null || people.data === undefined}
          >
            <PlusIcon aria-hidden="true" data-icon="inline-start" />
            Add person
          </Button>
        </span>
      </SettingRow>
      {[...removalErrors].map(([personId, message]) => (
        <p
          key={personId}
          role="alert"
          className="border-t border-line px-5 py-2 text-xs text-critical"
        >
          Couldn&apos;t remove {personName(personId)}: {message}
        </p>
      ))}
      {peopleList()}
      {edit !== null && (
        <PersonForm
          edit={edit}
          nameRef={nameRef}
          people={people.status === "success" ? people.data.data.items : null}
          onChange={setEdit}
          onDone={() => setEdit(null)}
        />
      )}
    </>
  );
}

/** The accounts several people use, which name no person, with add and remove. */
function SharedAccountsSetting() {
  const queryClient = useQueryClient();
  const shared = useGetSharedAccounts();
  const save = usePutSharedAccounts({
    mutation: {
      // The stored set shows at once; marking an account shared moves it out of its person.
      onSuccess: (response) => {
        const queryKey = getGetSharedAccountsQueryKey();
        queryClient.setQueryData(queryKey, response);
        return Promise.all([
          queryClient.invalidateQueries({ queryKey }),
          queryClient.invalidateQueries({ queryKey: getListPeopleQueryKey() }),
        ]);
      },
    },
  });
  // A person's save can move an account out of the set; it stays pending until the set is read again.
  const personSaveCount =
    useIsMutating({ mutationKey: getCreatePersonMutationKey() }) +
    useIsMutating({ mutationKey: getPutPersonMutationKey() });
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);
  const errorId = useId();

  const saveAccounts = (
    accounts: readonly string[],
    { onSuccess = noop }: { onSuccess?: () => void } = {},
  ) => {
    setError(null);
    save.mutate(
      { data: { accounts: [...accounts] } },
      {
        onSuccess,
        onError: (failure) =>
          setError(
            problemFieldErrors(failure.info, { fields: new Map(), form: "form" }).get("form") ??
              null,
          ),
      },
    );
  };

  const handleSubmit = (event: FormEvent<HTMLFormElement>, accounts: readonly string[]) => {
    event.preventDefault();
    const account = draft.trim();
    if (account === "") {
      setError("Enter the account id to mark shared");
      return;
    }
    if (accounts.includes(account)) {
      setDraft("");
      return;
    }
    saveAccounts([...accounts, account], { onSuccess: () => setDraft("") });
  };

  if (shared.status === "pending") {
    return (
      <SettingRow title="Shared accounts" description={SHARED_ACCOUNTS_DESCRIPTION}>
        <Skeleton className="h-7 w-40" />
      </SettingRow>
    );
  }
  const loadError = shared.status === "error" && (
    <LoadError
      what="Shared accounts"
      error={shared.error}
      lastGoodTime={shared.data === undefined ? null : formatClockTime(shared.dataUpdatedAt)}
      onRetry={() => void shared.refetch()}
    />
  );
  // A failed refresh keeps the accounts on screen, its error under the input.
  if (shared.data === undefined) {
    return (
      <SettingRow title="Shared accounts" description={SHARED_ACCOUNTS_DESCRIPTION}>
        {loadError}
      </SettingRow>
    );
  }
  const { accounts } = shared.data.data;
  // A save sends the whole set, so the controls wait for a read that no save has overtaken: one of
  // their own, a person's that moved an account, or a refresh that failed and left an older set.
  const isLocked = save.isPending || personSaveCount > 0 || shared.status === "error";
  return (
    <>
      <SettingRow title="Shared accounts" description={SHARED_ACCOUNTS_DESCRIPTION}>
        <form
          noValidate
          onSubmit={(event) => handleSubmit(event, accounts)}
          className="flex flex-col items-end gap-1"
        >
          <div className="flex items-center gap-1.5">
            {loadError}
            <Input
              aria-label="Shared account"
              aria-invalid={error !== null || undefined}
              aria-describedby={error === null ? undefined : errorId}
              placeholder="Account id"
              disabled={isLocked}
              value={draft}
              onChange={(event) => {
                setDraft(event.target.value);
                setError(null);
              }}
              className="w-40"
            />
            <Button type="submit" disabled={isLocked} loading={save.isPending}>
              Add
            </Button>
          </div>
          {error !== null && <FieldError id={errorId}>{error}</FieldError>}
        </form>
      </SettingRow>
      {accounts.length === 0 ? (
        // One line under the row that adds the first, so the section ends where its content does.
        <TableEmpty className="h-8 justify-start">No shared accounts</TableEmpty>
      ) : (
        <Table variant="ruled">
          <TableBody>
            {accounts.map((account) => (
              <TableRow key={account}>
                <TableCell className="max-w-0">
                  <TruncatedText className="font-mono text-xs">{account}</TruncatedText>
                </TableCell>
                <TableCell className="w-16 text-right pointer-coarse:h-11">
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`Remove ${account}`}
                    disabled={isLocked}
                    onClick={() => saveAccounts(accounts.filter((other) => other !== account))}
                    className="-mr-1.25"
                  >
                    <Trash2Icon aria-hidden="true" className="size-3.5" />
                  </Button>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
    </>
  );
}

const SHARED_ACCOUNTS_DESCRIPTION =
  "Accounts several people use; their calls count by scry.person or host.";

/** The "Usage and cost" settings section: people and shared accounts. */
export function UsageCostSettings() {
  return (
    <>
      <PeopleSetting />
      <SharedAccountsSetting />
    </>
  );
}
