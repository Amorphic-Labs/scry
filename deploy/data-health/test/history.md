| Run | Window start (UTC) | Stage | Stream | Colour | Metric | Numerator | Denominator | Percent | Window | Note |
|---|---|---|---|---|---|---|---|---|---|---|
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | a defect under the floor | red | dropped records | 1 | 4 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | capture | active in many hours | not graded | C3 sessions with a log | 40 | 40 | 100.00% | 7d |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | at green | green | C1 continuity | 99 | 100 | 99.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | at yellow | yellow | C1 continuity | 90 | 100 | 90.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | - | capture | claude-code.otel spans | not graded | - | - | - | - | - | not set up: OTEL_TRACES_EXPORTER off |
| 2026-11-08T00:01:00+00:00 | - | capture | codex.hook | not graded | - | - | - | - | - | no codex session log since the window's start |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | codex.otel metrics | grey | C1 continuity | 0 | 0 | - | 24h | Codex metric points carry no session or thread key (codex:codex-rs/otel/src/metrics/tags.rs:38-56 at rust-v0.165.0) |
| 2026-11-08T00:01:00+00:00 | - | capture | grok-build.updates | not used | - | - | - | - | - | no grok-build session log in the 7 days |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | scry.agent | yellow | held records | 3 | 24 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | under the floor | not graded | C1 continuity | 99 | 99 | 100.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | capture | under yellow | red | C1 continuity | 899 | 1000 | 89.90% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | a thin hour | green | ingest lag p95 s | 10 | 5000 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | - | raw store | antigravity.transcript | grey | V1 version stamped | - | - | - | - | agy 1.5.30 transcript steps carry no writer version |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | at green | green | ingest lag p95 s | 60 | 100 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | at yellow | yellow | ingest lag p95 s | 900 | 100 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | - | raw store | claude-code.hook | red | - | - | - | - | - | no records |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | claude-code.quota | not graded | ingest lag p95 s | 2 | 50 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | - | raw store | codex.hook | grey | V1 version stamped | - | - | - | - | Codex's hook input carries no version (codex:codex-rs/hooks/src/schema.rs:500-511 at rust-v0.165.0) |
| 2026-11-08T00:01:00+00:00 | - | raw store | grok-build.sdk | grey | V1 version stamped | - | - | - | - | The local Grok Build SDK run ledger carries no writer version |
| 2026-11-08T00:01:00+00:00 | - | raw store | grok-build.updates | grey | V1 version stamped | - | - | - | - | Grok Build 1.0.45 session/update records carry no writer version |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | nothing read | red | ingest lag p95 s | 0 | 0 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | over yellow | red | ingest lag p95 s | 901 | 100 | - | 24h | hours: 2 red, 0 yellow; first red at 2026-11-07T03Z: 1200 over 100 records; yellow V1 version stamped 99 of 100 (99.00%) 24h |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | raw store | under the floor | not graded | ingest lag p95 s | 3 | 2 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a count at the floor | green | K1 untested records unmapped | 0 | 100 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a count under the floor | not graded | K1 untested records unmapped | 0 | 99 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a red hour | red | M3 normalize coverage | 2000 | 2000 | 100.00% | 24h | hours: 1 red, 1 yellow; first red at 2026-11-07T06Z: 500 of 1000 (50.00%) |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a small hour | green | M3 normalize coverage | 1000 | 1000 | 100.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a small stream | yellow | M3 torn lines | 1 | 1 | - | 24h | half-written by the harness in rollout-a.jsonl |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a thin hour | green | M3 kinds never mapped | 0 | 100 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | a yellow hour | yellow | M3 normalize coverage | 1000 | 1000 | 100.00% | 24h | hours: 0 red, 1 yellow; first yellow at 2026-11-07T05Z: 999 of 1000 (99.90%) |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | normalize | claude-code.transcript | yellow | K2 undeclared fields | 3 | 5000 | - | 7d |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | codex.otel events | green | R0 control totals | 500 | 500 | 100.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | counted a little over | yellow | R0 control totals | 1001 | 1000 | 100.10% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | counted once | green | R0 control totals | 1000 | 1000 | 100.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | counted short | red | R0 control totals | 998 | 1000 | 99.80% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | counted twice | red | R0 control totals | 2000 | 1000 | 200.00% | 24h |  |
| 2026-11-08T00:01:00+00:00 | 2026-11-06T23:00:00Z | normalize | counted with no raw | red | R0 control totals | 5 | 0 | - | 24h |  |
| 2026-11-08T00:01:00+00:00 | - | link | antigravity.transcript | grey | M4 root turns ended | - | - | - | - | agy 1.5.30 records step creation, not turn completion |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | link | at green | green | unlinked tier_of | 5 | 1000 | 0.50% | 7d |  |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | link | at yellow | yellow | unlinked tier_of | 50 | 1000 | 5.00% | 7d |  |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | link | broken in the last day | red | unlinked tier_of | 30 | 20000 | 0.15% | 7d | last 24 hours: 30 of 120 (25.00%) |
| 2026-11-08T00:01:00+00:00 | - | link | codex.rollout | not graded | - | - | - | - | - | no codex session log since the window's start |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | link | over yellow | red | unlinked tier_of | 51 | 1000 | 5.10% | 7d |  |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | link | too few in the last day | green | unlinked tier_of | 12 | 20000 | 0.06% | 7d |  |
| 2026-11-08T00:01:00+00:00 | - | derived | antigravity.transcript | grey | M6 background sessions billing known | - | - | - | - | agy 1.5.30 records no billing mode |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | derived | claude-code.transcript | not graded | M6 sessions ended | 100 | 200 | 50.00% | 7d | claude-code.hook SessionEnd not set up: hooks.SessionEnd off |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | derived | codex.rollout | red | M6 sessions ended | 150 | 200 | 75.00% | 7d |  |
| 2026-11-08T00:01:00+00:00 | - | derived | grok-build.sdk | grey | M6 sessions billing known | - | - | - | - | The Grok Build SDK run ledger records no billing mode |
| 2026-11-08T00:01:00+00:00 | - | derived | grok-build.updates | grey | M6 background sessions billing known | - | - | - | - | Grok Build 1.0.45 records no billing mode |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | api read | codex | green | Q1 session read errors | 0 | 102 | 0.00% | 7d |  |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | api read | under the floor | not graded | Q1 session read p95 ms | 150 | 30 | - | 7d |  |
| 2026-11-08T00:01:00+00:00 | - | page | accepted only | accepted | P1 call billing unknown without a rollout | - | - | - | - | an accepted limit, alone in its cell |
| 2026-11-08T00:01:00+00:00 | - | page | antigravity | grey | P1 call billing unknown | - | - | - | - | agy 1.5.30 records no billing mode |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | page | claude-code | not graded | P1 call untimed | 60 | 500 | 12.00% | 7d | claude-code.otel events not set up: OTEL_LOGS_EXPORTER off |
| 2026-11-08T00:01:00+00:00 | 2026-10-31T23:00:00Z | page | codex | red | P1 tool call permission missing | 60 | 500 | 12.00% | 7d |  |
| 2026-11-08T00:01:00+00:00 | - | page | grok-build | grey | P1 call billing unknown | - | - | - | - | Grok Build 1.0.45 OTLP logs report no billing mode |
