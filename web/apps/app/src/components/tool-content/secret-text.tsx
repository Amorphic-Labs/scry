import { revealSecrets } from "@scry/api/endpoints/sessions/sessions";
import type { revealSecretsResponseSuccess } from "@scry/api/endpoints/sessions/sessions";
import type { ContentRevisionOutput, SecretSource } from "@scry/api/model";
import { useMutation } from "@tanstack/react-query";
import type { UseMutationResult } from "@tanstack/react-query";
import LockIcon from "lucide-react/icons/lock";
import { Button } from "#/components/ui/button";

/**
 * The placeholder content holds in place of each secret the sanitizer tagged, naming its rule and
 * its index in the message's secrets.
 */
const PLACEHOLDER = /\[secret:([\w-]+):(\d+)\]/g;

/** A run of a text: plain, or a masked secret's placeholder, whose `text` it is. */
export type TextPart =
  | { readonly kind: "text"; readonly text: string }
  | {
      readonly kind: "secret";
      readonly text: string;
      readonly rule: string;
      readonly index: number;
    };

/** `text` split into its plain runs and its secret placeholders, in order. */
export function textParts(text: string): TextPart[] {
  const parts: TextPart[] = [];
  let done = 0;
  for (const match of text.matchAll(PLACEHOLDER)) {
    // The pattern fills both groups whenever it matches.
    const [placeholder, rule = "", index = "0"] = match;
    if (match.index > done) {
      parts.push({ kind: "text", text: text.slice(done, match.index) });
    }
    parts.push({ kind: "secret", text: placeholder, rule, index: Number(index) });
    done = match.index + placeholder.length;
  }
  if (done < text.length) {
    parts.push({ kind: "text", text: text.slice(done) });
  }
  return parts;
}

/** Where a reveal of a message's secrets stands. */
type RevealState =
  | { readonly status: "masked" | "reading" | "failed" }
  | { readonly status: "revealed"; readonly secrets: readonly string[] };

/** A reveal of a message's secrets: its state, and `reveal`, which asks for them, or again after a failed read. */
export interface SecretReveal {
  readonly state: RevealState;
  readonly reveal: () => void;
}

/** The content row whose secrets a reveal reads: a message, stored arguments or stored result. */
export interface RevealSource {
  readonly sessionId: string;
  readonly source: SecretSource;
  /** The message's or the tool call's id. */
  readonly id: string;
  /** The shown row's revision: the server reveals only a row it still selects at it. */
  readonly revision: ContentRevisionOutput;
}

/**
 * The reveal of `revealSource`'s secrets, which reads them only when `reveal` is called. It is a
 * mutation, not a query, so no refocus, refresh or remount reads them again, and nothing keeps
 * them once the component unmounts.
 */
export function useSecretReveal(revealSource: RevealSource): SecretReveal {
  const { sessionId, source, id, revision } = revealSource;
  const mutation = useMutation({
    mutationFn: () => revealSecrets(sessionId, source, id, revision),
    gcTime: 0,
  });
  return { state: revealState(mutation), reveal: () => mutation.mutate() };
}

function revealState(
  mutation: UseMutationResult<revealSecretsResponseSuccess, Error, void>,
): RevealState {
  switch (mutation.status) {
    case "idle":
      return { status: "masked" };
    case "pending":
      return { status: "reading" };
    case "error":
      return { status: "failed" };
    case "success":
      return { status: "revealed", secrets: mutation.data.data.secrets };
    default: {
      const unknown: never = mutation;
      throw new Error(`cannot read reveal status ${JSON.stringify(unknown)}`);
    }
  }
}

interface SecretTextProps {
  /** A message's text, which may hold secret placeholders. */
  text: string;
  /** The message's content row, whose secrets a reveal reads. */
  source: RevealSource;
}

/** `text` with each masked secret drawn as a button that reveals it. */
export function SecretText({ text, source }: SecretTextProps) {
  return textParts(text).map((part, index) =>
    part.kind === "text" ? (
      part.text
    ) : (
      // Keyed by the whole source, so a row of another revision starts masked.
      <MaskedSecret
        key={`${JSON.stringify(source)}:${String(index)}`}
        part={part}
        source={source}
      />
    ),
  );
}

/**
 * One masked secret: a button naming its rule, which asks for the message's secrets only once
 * clicked, so a secret leaves the server only on an explicit reveal. Placeholder text the message
 * holds no secret for, such as a prompt quoting one, reads as the text it is once revealed.
 */
function MaskedSecret({
  part,
  source,
}: {
  part: Extract<TextPart, { kind: "secret" }>;
  source: RevealSource;
}) {
  const { state, reveal } = useSecretReveal(source);
  const button = (
    <Button
      variant="secondary"
      size="xs"
      loading={state.status === "reading"}
      aria-label={`Reveal the ${part.rule} secret`}
      onClick={reveal}
    >
      <LockIcon aria-hidden="true" data-icon="inline-start" />
      {part.rule}
    </Button>
  );
  switch (state.status) {
    case "masked":
    case "reading":
      return button;
    case "failed":
      return (
        <>
          {button}
          <span className="text-xs text-critical"> can't reveal</span>
        </>
      );
    case "revealed": {
      const secret = state.secrets[part.index];
      return secret === undefined ? (
        part.text
      ) : (
        // Exactly as stored, in text that collapses its spaces too.
        <code className="rounded-sm bg-muted px-1 font-mono text-xs whitespace-pre-wrap">
          {secret}
        </code>
      );
    }
    default: {
      const unknown: never = state;
      throw new Error(`cannot draw reveal state ${JSON.stringify(unknown)}`);
    }
  }
}
