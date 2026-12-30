import { Link } from "@tanstack/react-router";
import { harnessLabel, isHarness } from "#/lib/harness";
import { modelName } from "#/lib/model-name";
import { HarnessMark } from "./ui/harness-mark";
import { useRowTooltip } from "./ui/row-tooltip";
import { ROW_LINK } from "./ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "./ui/tooltip";
import { TruncatedText } from "./ui/truncated-text";

interface ModelSessionsProps {
  model: string | null;
  harness: string | null;
  /** Usage already opens a spend breakdown on focus. Latency shows the destination instead. */
  opensOnRowFocus: boolean;
}

/** A model row leads to sessions whose root uses it as its primary model, a narrower set than all calls. */
export function ModelSessions({ model, harness, opensOnRowFocus }: ModelSessionsProps) {
  const name = modelName(model);
  const { open, onOpenChange, isInstant } = useRowTooltip();
  return (
    <span className="flex max-w-40 min-w-0 items-center gap-1.5">
      <TruncatedText className="inline-flex shrink-0" tip={harnessLabel(harness)}>
        <HarnessMark harness={harness} />
      </TruncatedText>
      {model === null || model === "" ? (
        <TruncatedText>{name}</TruncatedText>
      ) : (
        <Link
          from="/"
          className={`${ROW_LINK} min-w-0 shrink underline-offset-2 hover:underline focus-visible:underline`}
          to="/sessions"
          // A pointer or keyboard sweep would start a separate Sessions read for each model.
          preload={false}
          search={{
            model: [model],
            ...(harness !== null && isHarness(harness) ? { harness: [harness] } : {}),
          }}
          aria-label={`View ${harnessLabel(harness)} sessions with ${name} as primary model (${model})`}
        >
          {/* Anchor the tooltip to the text alone. The link's stretched box covers every cell. */}
          <Tooltip {...(opensOnRowFocus ? { open, onOpenChange } : {})}>
            <TooltipTrigger render={<span className="relative z-1 block truncate" />}>
              {name}
            </TooltipTrigger>
            <TooltipContent isInstant={opensOnRowFocus && isInstant}>
              {model}
              <br />
              View sessions with this primary model
            </TooltipContent>
          </Tooltip>
        </Link>
      )}
    </span>
  );
}
