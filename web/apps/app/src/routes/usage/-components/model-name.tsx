import { TruncatedText } from "#/components/ui/truncated-text";
import { modelName } from "#/lib/model-name";

/** A model's name in words, its id in the title. */
export function ModelName({ model }: { model: string | null }) {
  return (
    <TruncatedText {...(model === null ? {} : { tip: model })}>{modelName(model)}</TruncatedText>
  );
}
