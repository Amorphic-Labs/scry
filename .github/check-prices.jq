# Prints each model scry has no base price for, and each rate that differs from scry's. Inputs:
# models.dev's api.json, which dates each release, then LiteLLM's price list, which follows price
# changes the same day. $prices is scry's own catalog (web/apps/app/dev-data/catalog/prices.json).
# A line says to read the maker's price page, never to copy the list: resellers and promotions are
# often wrong there. Not compared: a rate scry has no row for, Claude's fast mode, which LiteLLM
# keeps as a multiple, the prompt size a long rate starts at, and a change announced for a later day.
def makers: ["anthropic", "openai", "google", "xai"];

# scry's rates of each model and key in force since $settled, three days ago: the list may follow a
# dated change late, and a maker's day starts later than UTC's.
(reduce ($prices[0] | sort_by(.effective_from)[] | select(.region == "" and .effective_from <= $today)) as $p ({};
  .[$p.model]["\($p.bucket) \($p.speed) \($p.service_tier) \($p.prompt_tier)"] |=
    (if $p.effective_from <= $settled then [] else . // [] end) + [$p.nano_usd_per_mtok])) as $ours
# A list that changes its shape would otherwise read as "nothing differs".
| def need($found; $what): if $found then . else error("the list has no \($what)") end;
  (input | . as $lists | makers[] as $maker | $lists[$maker].models // {} | map(select(.release_date and .tool_call))
    | need(length > 0; "\($maker) models with release_date and tool_call") | .[]
    # OpenAI's healthcare configurations aren't offered in any agent; a "-latest" id is an alias.
    | select(.release_date >= $since and (.id | test("-(healthcare|latest)$") | not))
    | select($ours[.id] | .["input_uncached standard  base"] and .["output standard  base"] | not)
    | "no price: \(.id), released \(.release_date)" | need(test("[[:cntrl:]]") | not; "printable model or release date")),
  ({input_cost_per_token: "input_uncached", cache_read_input_token_cost: "cache_read",
    cache_creation_input_token_cost: "cache_write_5m", cache_creation_input_token_cost_above_1hr: "cache_write_1h",
    cache_creation_input_token_cost_above_12hr: "cache_write_1h", output_cost_per_token: "output"} as $buckets
    | {"": "standard ", _priority: "fast ", _ultrafast: "ultrafast ", _flex: "standard flex"} as $speeds
    | {"": "base", _above_100k_tokens: "long", _above_200k_tokens: "long", _above_256k_tokens: "long", _above_272k_tokens: "long"} as $tiers
    | input | map_values(select((.litellm_provider | IN("anthropic", "openai", "gemini", "xai")) and (.mode | IN("chat", "responses"))))
    | . as $list
    | need(all($buckets | keys[]; . as $field | any($list[]; has($field))); "rate under one of \($buckets | keys)")
    | to_entries[] | (.key | sub("^(gemini|xai)/"; "")) as $model | .value as $theirs
    | ($buckets | to_entries[]) as $bucket | ($speeds | to_entries[]) as $speed | ($tiers | to_entries[]) as $tier
    | "\($bucket.value) \($speed.value) \($tier.value)" as $key
    # Dollars per token to billionths of a dollar per million tokens.
    | ($theirs[$bucket.key + $tier.key + $speed.key] // empty | . * 1e15 | round) as $nano
    | $ours[$model][$key] // empty | select(index($nano) | not)
    | "rate differs: \($model) \($key): scry $\(last / 1e9), LiteLLM $\($nano / 1e9)"
    | need(test("[[:cntrl:]]") | not; "printable model or rate"))
