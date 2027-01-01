// Claude ids: claude-<variant>-<major>-<minor>, such as claude-opus-5-5.
const CLAUDE = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?$/u;
// A minor version or a named variant identifies the model. Bare family ids stay as recorded.
const VERSIONED = /^(gpt|grok)-(\d+(?:\.\d+)?)(?:-([a-z]+))?$/u;
// Antigravity can request a thinking level without the served model id naming it.
const GEMINI =
  /^gemini-(?:(\d+(?:\.\d+)?)-)?(helium|hydrogen|neon|carbon|argon|pro|flash|flash-lite)(?:-(low|medium|high|xhigh))?$/u;

function capitalised(word: string): string {
  return `${word.charAt(0).toUpperCase()}${word.slice(1)}`;
}

/**
 * A model's name as people say it (web/DESIGN.md "Type"): "Opus 5.5" for claude-opus-5-5,
 * "GPT 6.1 Sol" for gpt-6.1-sol, Grok variants and Gemini models with their thinking levels.
 * Unrecognised ids stay as recorded. A missing id reads "Unknown model".
 * The raw id stays in titles and wherever it is copied or filtered by.
 */
export function modelName(model: string | null): string {
  if (model === null) return "Unknown model";
  const claude = CLAUDE.exec(model);
  if (claude !== null) {
    const [, variant = "", major = "", minor] = claude;
    return `${capitalised(variant)} ${major}${minor === undefined ? "" : `.${minor}`}`;
  }
  const versioned = VERSIONED.exec(model);
  if (versioned !== null) {
    const [, maker, version = "", variant = ""] = versioned;
    if (variant === "" && !version.includes(".")) return model;
    return [maker === "gpt" ? "GPT" : "Grok", version, capitalised(variant)]
      .filter(Boolean)
      .join(" ");
  }
  if (model === "grok-bot-default") return "Grok Bot Default";
  const gemini = GEMINI.exec(model);
  if (gemini !== null) {
    const [, version, variant = "", level = ""] = gemini;
    const thinking = level === "xhigh" ? "Extra High" : capitalised(level);
    return ["Gemini", version, ...variant.split("-").map(capitalised), thinking]
      .filter(Boolean)
      .join(" ");
  }
  return model;
}
