const ACRONYMS = new Map(
  "API CI CLI CSS DB DOM E2E GHA HTML HTTP HTTPS IDE JSON LLM MCP OTel PR QA RPC SDK SQL SRE SSH TLS TS TUI UI URL UX XML YAML"
    .split(" ")
    .map((word) => [word.toLowerCase(), word]),
);

/** Read simple tags as words, preserving custom casing and namespaced identifiers. */
export function displayTag(tag: string): string {
  if (!/^[a-zA-Z0-9]+(?:(?:-|__?)[a-zA-Z0-9]+)*$/u.test(tag)) return tag;
  if (tag === "builtin") return "Built-in";
  return tag
    .split(/-|__?/u)
    .map((word, index) => {
      if (/[A-Z]/u.test(word)) return word;
      return (
        ACRONYMS.get(word) ?? (index === 0 ? word.charAt(0).toUpperCase() + word.slice(1) : word)
      );
    })
    .join(" ");
}
