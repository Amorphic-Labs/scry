def reading($name; $stream; known):
    ["derived", $name, $stream, (map(select(known)) | length), length, "7d"] | @tsv;

INDEX($sdk_sessions | split("\n")[] | select(length > 0); .) as $sdk
| INDEX($temporary_without_hooks | split("\n")[] | select(length > 0); .) as $temporary_ids
| INDEX($quota_boundary_sessions | split("\n")[] | select(length > 0); .) as $boundary_ids
| def session_stream:
    if .harness == "grok-build" and $sdk[.id] != null then "grok-build.sdk"
    else $log_streams[.harness] // .harness end;
group_by([session_stream, .is_background])[]
| .[0] as $first
| ($first | session_stream) as $stream
| (if $first.is_background then "M6 background sessions " else "M6 sessions " end) as $metric
| (if $first.is_background and $first.harness == "codex" then map(select($temporary_ids[.id // ""] == null)) else . end) as $eligible
| (if length > ($eligible | length) then
       (length - ($eligible | length)) as $excluded
       | ("ended", "with a folder") as $fact
       | ["excluded", ($metric + $fact), $stream, $excluded, (if $excluded == 1 then "temporary run without hooks" else "temporary runs without hooks" end), "derived"] | @tsv
   else empty end),
  ($eligible | reading($metric + "ended"; $stream; .status != "unknown")),
  reading($metric + "titled"; $stream; .title != null),
  reading($metric + "with an account"; $stream; (.accounts | length) > 0 or (.installs | length) > 0),
  ($eligible | reading($metric + "with a folder"; $stream; .cwd != null)),
  # The API sums only priced lines. An unpriced call can leave the unknown amount at zero.
  (map(select(.llm_call_count > 0))
   | map(select($boundary_ids[.id // ""] == null or .unpriced_line_count > 0)) as $graded
   | (length - ($graded | length) | select(. > 0)
      | ["excluded", ($metric + "billing known"), $stream, ., (if . == 1 then "session at a quota boundary" else "sessions at a quota boundary" end), "derived"] | @tsv),
     ($graded | reading($metric + "billing known"; $stream;
        .unpriced_line_count == 0 and .cost_estimated_nano_usd.unknown == 0))),
  (if $first.is_background and $first.harness == "codex" then
       map(select(.orchestrator.thread_title != null))
       | reading("M6 background thread titles shown"; $stream; .title == .orchestrator.thread_title)
   else empty end)
