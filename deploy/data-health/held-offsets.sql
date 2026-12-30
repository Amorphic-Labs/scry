-- M1's last held line start, in decompressed bytes. A Claude project can move.
-- Keep the session and subagent path together, and disambiguate copies by project.
-- Codex moves rollouts between folders. Grok Build reuses updates.jsonl in every
-- group and session directory. Hash both keys so no paths leave raw.
-- An empty digest marks the last held offset and carries an optional in-window
-- scan hint. A nonempty digest identifies a fragment at its own offset.
WITH replaceRegexpOne(LogAttributes['scry.file'], '[.]zst$', '') AS path,
    multiIf(stream = 'codex.rollout', basename(path),
        stream = 'antigravity.transcript',
        extract(path, '(?:^|/)(antigravity(?:-cli)?/brain/[^/]+/[.]system_generated/logs/transcript_full[.]jsonl)$'),
        stream = 'grok-build.updates', extract(path, '(?:^|/)(sessions/[^/]+/[^/]+/updates[.]jsonl)$'),
        extract(path, '(?:^|/)(projects/[^/]+/(?:[^/]+/subagents/(?:workflows/[^/]+/)?)?[^/]+)$')) AS log_key,
    replaceRegexpOne(log_key, '^projects/[^/]+/', '') AS session_path
SELECT lower(hex(SHA256(concat(stream, '/', session_path)))), lower(hex(SHA256(log_key))),
    max(toUInt64OrZero(LogAttributes['scry.offset'])), '',
    maxIf(toUInt64OrZero(LogAttributes['scry.offset']), stream = 'codex.rollout' AND Timestamp >= {start} AND Timestamp < {end})
FROM raw_otel_logs WHERE stream IN ('claude-code.transcript', 'codex.rollout', 'antigravity.transcript', 'grok-build.updates')
    AND (stream != 'grok-build.updates' OR toUInt64OrNull(LogAttributes['scry.offset']) IS NOT NULL)
GROUP BY ALL

-- An undated fragment already held before the window cannot establish new
-- activity. Match the exact bytes and offset. Bound extra reads to one day.
UNION ALL
WITH basename(replaceRegexpOne(LogAttributes['scry.file'], '[.]zst$', '')) AS name,
    toUInt64OrNull(LogAttributes['scry.offset']) AS position_in_file
SELECT lower(hex(SHA256(concat('codex.rollout/', name)))), lower(hex(SHA256(name))),
    assumeNotNull(position_in_file), lower(hex(SHA256(Body))), toUInt64(0)
FROM raw_otel_logs
PREWHERE stream = 'codex.rollout' AND InsertTime >= {start} - INTERVAL 1 DAY AND InsertTime < {start}
WHERE position_in_file IS NOT NULL AND NOT isValidJSON(Body)
