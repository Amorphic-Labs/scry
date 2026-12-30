import { TruncatedText } from "#/components/ui/truncated-text";
import { InlineTip } from "#/components/ui/inline-tip";
import { HarnessLogo } from "#/components/ui/harness-logo";
import { harnessName, isHarness } from "#/lib/harness";

interface SourceCellProps {
  harness: string | null;
  source: string;
}

/** The readable name of each harness stream role. */
const ROLE_NAMES = {
  otel: "OTel",
  transcript: "Transcripts",
  metadata: "Metadata",
  rollout: "Rollouts",
  sdk: "SDK run ledger",
  hook: "Hooks",
  quota: "Quota",
} as const;

/** The role names in the order a harness's lights show. */
export const ROLE_ORDER: readonly string[] = Object.values(ROLE_NAMES);

/** A recorded stream's readable role; unrecognized streams keep their exact identifier. */
export function sourceName(source: string): string {
  switch (source) {
    case "antigravity.metadata":
      return ROLE_NAMES.metadata;
    case "antigravity.transcript":
    case "claude-code.transcript":
    case "grok-build.updates":
      return ROLE_NAMES.transcript;
    case "codex.rollout":
      return ROLE_NAMES.rollout;
    case "grok-build.sdk":
      return ROLE_NAMES.sdk;
    case "claude-code.otel":
    case "codex.otel":
    case "grok-build.otel":
      return ROLE_NAMES.otel;
    case "claude-code.hook":
    case "codex.hook":
      return ROLE_NAMES.hook;
    case "claude-code.quota":
    case "codex.quota":
      return ROLE_NAMES.quota;
    case "t3code.state":
      return "T3 Code";
    case "scry.agent":
      return "Agent";
    case "scry.collector":
      return "Collector";
    case "scry.server":
      return "Server";
    default:
      return source;
  }
}

interface StreamNamesProps {
  streams: readonly string[];
}

/** Show stream roles together and keep the exact source identifiers in the tip. */
export function StreamNames({ streams }: StreamNamesProps) {
  const label = streams.map(sourceName).join(", ");
  const raw = streams.join(", ");
  return (
    <InlineTip {...(label === raw ? {} : { tip: raw })}>
      <span className="text-xs">{label}</span>
    </InlineTip>
  );
}

/** A stream with its harness: where a loss or gap happened, or the stream a panel names. */
export function SourceCell({ harness, source }: SourceCellProps) {
  const name = sourceName(source);
  const isKnownHarness = harness !== null && isHarness(harness);
  // A known stream's role follows its harness's name as a common noun ("Claude Code transcripts");
  // OTel and SDK keep their case, and any other identifier stays as recorded.
  const hasAcronym = name === ROLE_NAMES.otel || name === ROLE_NAMES.sdk;
  const label =
    isKnownHarness && name !== source
      ? `${harnessName(harness)} ${hasAcronym ? name : name.toLowerCase()}`
      : name;
  return (
    <span className="inline-flex min-w-0 items-center gap-2">
      {/* The logo's box holds its place without one, so every label in a column starts at one x. */}
      <span aria-hidden="true" className="grid size-3.5 shrink-0 place-items-center">
        {isKnownHarness && <HarnessLogo harness={harness} />}
      </span>
      <TruncatedText className="font-medium" {...(name === source ? {} : { tip: source })}>
        {label}
      </TruncatedText>
      {name !== source && <span className="sr-only">{source}</span>}
    </span>
  );
}
