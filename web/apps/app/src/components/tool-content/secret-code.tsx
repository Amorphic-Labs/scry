import LockIcon from "lucide-react/icons/lock";
import type { ReactNode } from "react";
import { Button } from "#/components/ui/button";
import { CodeBlock } from "#/components/ui/code-block";
import { countOf } from "#/components/charts/format";
import { textParts, useSecretReveal } from "./secret-text";
import type { RevealSource, TextPart } from "./secret-text";

interface SecretCodeProps {
  /** A tool call's arguments or result, which may hold secret placeholders. */
  code: string;
  /**
   * How the block shows `code` when `code` is JSON text, as a tool call's input is: a revealed
   * secret goes into its JSON string escaped, before this formats the whole.
   */
  showJson?: (json: string) => string;
  /** Presents the full substituted source after JSON formatting, as a rich body's own blocks. */
  renderCode?: (code: string) => ReactNode;
  /** The content row the code comes from, whose secrets a reveal reads. */
  source: RevealSource;
  /** Sets plain code under the label it belongs to, as `CodeBlock`'s `inset` does. */
  inset?: string | undefined;
  /** Opens with its lines wrapped, as `CodeBlock`'s `isWrappedAtFirst` does. */
  isWrappedAtFirst?: boolean;
}

/**
 * Recorded content as a code block; its masked secrets are read only after a reveal click.
 */
export function SecretCode({
  code,
  showJson,
  renderCode,
  source,
  inset,
  isWrappedAtFirst = false,
}: SecretCodeProps) {
  const parts = textParts(code);
  const secretCount = parts.filter((part) => part.kind === "secret").length;
  if (secretCount === 0)
    return (
      <CodeView
        code={showJson?.(code) ?? code}
        renderCode={renderCode}
        inset={inset}
        isWrappedAtFirst={isWrappedAtFirst}
        actions={null}
      />
    );
  return (
    <MaskedCode
      key={JSON.stringify(source)}
      parts={parts}
      secretCount={secretCount}
      showJson={showJson}
      source={source}
      renderCode={renderCode}
      inset={inset}
      isWrappedAtFirst={isWrappedAtFirst}
    />
  );
}

function MaskedCode({
  parts,
  secretCount,
  showJson,
  source,
  renderCode,
  inset,
  isWrappedAtFirst,
}: {
  parts: readonly TextPart[];
  secretCount: number;
  showJson: ((json: string) => string) | undefined;
  source: RevealSource;
  renderCode: ((code: string) => ReactNode) | undefined;
  inset: string | undefined;
  isWrappedAtFirst: boolean;
}) {
  const { state, reveal } = useSecretReveal(source);
  const values = state.status === "revealed" ? state.secrets : undefined;
  const revealed = parts
    .map((part) => {
      const value = part.kind === "text" ? undefined : values?.[part.index];
      // A placeholder the message holds no secret for, such as a quoted one, stays as its text.
      if (value === undefined) return part.text;
      return showJson === undefined ? value : JSON.stringify(value).slice(1, -1);
    })
    .join("");
  const code = showJson?.(revealed) ?? revealed;
  // The reveal sits with the block's own controls, at its top right.
  const actions = (
    <>
      {state.status === "failed" && (
        <span className="px-1 text-2xs text-critical">can&apos;t reveal</span>
      )}
      <Button
        variant="secondary"
        size="xs"
        disabled={values !== undefined}
        loading={state.status === "reading"}
        onClick={reveal}
      >
        <LockIcon aria-hidden="true" data-icon="inline-start" />
        {values === undefined ? `Reveal ${countOf(secretCount, "secret")}` : "Revealed"}
      </Button>
    </>
  );
  return (
    <CodeView
      code={code}
      renderCode={renderCode}
      inset={inset}
      isWrappedAtFirst={isWrappedAtFirst}
      actions={actions}
    />
  );
}

/**
 * The code as one block with its Wrap and Copy controls inside it, `actions` before them, or as a
 * rich body's own blocks, each with its own controls.
 */
function CodeView({
  code,
  renderCode,
  inset,
  isWrappedAtFirst,
  actions,
}: {
  code: string;
  renderCode: ((code: string) => ReactNode) | undefined;
  inset: string | undefined;
  isWrappedAtFirst: boolean;
  actions: ReactNode;
}) {
  if (renderCode === undefined) {
    return (
      <CodeBlock
        code={code}
        {...(inset === undefined ? {} : { inset })}
        {...(actions === null ? {} : { actions })}
        isWrappedAtFirst={isWrappedAtFirst}
      />
    );
  }
  return (
    <>
      {/* A rich body holds several blocks, so its reveal leads them, at the body's 20px inset. */}
      {actions !== null && (
        <div className="flex min-h-11 items-center justify-end gap-2 border-t border-line px-5">
          {actions}
        </div>
      )}
      {renderCode(code)}
    </>
  );
}
