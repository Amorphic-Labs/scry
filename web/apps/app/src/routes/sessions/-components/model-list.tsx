import { CappedList } from "#/components/ui/capped-list";
import { TruncatedText } from "#/components/ui/truncated-text";
import { modelName } from "#/lib/model-name";

interface ModelListProps {
  /** The session's models, most-used first, as the API sends them. */
  models: readonly string[];
}

/** A session's models, most-used first, capped at one. */
export function ModelList({ models }: ModelListProps) {
  return (
    <CappedList
      items={models}
      limit={1}
      noun="models"
      keyOf={(model) => model}
      renderItem={(model) => (
        // The model's raw id in the shared tooltip.
        <TruncatedText tip={model} className="relative z-1">
          {modelName(model)}
        </TruncatedText>
      )}
    />
  );
}
