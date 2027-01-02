//! Writes the upgrade test's session files and independent per-session counts.

use std::fs;
use std::io::Write;
use std::path::Path;

use scry_known_totals::{Harness, History, Trouble};
use scry_schema::{HarnessKind, NativeId, Owner, SessionId};
use serde_json::json;

fn main() -> anyhow::Result<()> {
    let mut sessions = Vec::new();
    for harness in Harness::ALL {
        let kind: HarnessKind = harness.as_str().parse()?;
        let mut cases = vec![
            ("ordinary", vec![]),
            ("resume", vec![Trouble::Resume]),
            ("subagent", vec![Trouble::Subagent]),
            ("fork", vec![Trouble::Fork]),
            ("decimal", vec![Trouble::DecimalCounts]),
        ];
        if harness == Harness::ClaudeCode {
            cases.push(("headless", vec![Trouble::HeadlessFork]));
            cases.push(("advisor", vec![Trouble::Advisor]));
        } else {
            cases.push(("cumulative", vec![Trouble::OlderRelease]));
            cases.push(("missing usage", vec![Trouble::MissingUsageRecords]));
        }
        for (seed, (case, troubles)) in (100..).zip(cases) {
            let history = History::invent(harness, &troubles, seed);
            for file in &history.files {
                let path = Path::new(harness.as_str()).join(&file.path);
                fs::create_dir_all(path.parent().expect("a session has a folder"))?;
                fs::write(&path, &file.bytes)?;
                if harness == Harness::ClaudeCode && case == "resume" {
                    let title = json!({
                        "type": "custom-title", "customTitle": "Rename the helper",
                        "sessionId": path.file_stem().expect("a transcript").to_str(),
                        "timestamp": "2026-08-22T00:00:00Z",
                        "uuid": "00000000-0000-4000-8000-000000000001"
                    });
                    writeln!(fs::OpenOptions::new().append(true).open(path)?, "{title}")?;
                }
            }
            for (session, totals) in history.totals() {
                let native: NativeId = session.parse()?;
                let id = SessionId::derive(Owner::Harness(&kind), &[&native]);
                let tokens = totals.tokens;
                sessions.push(json!({
                    "id": id.to_string(), "harness": harness.as_str(), "case": case,
                    "counts": [totals.calls, tokens.input_uncached, tokens.cache_read,
                        tokens.cache_write_5m, tokens.cache_write_1h, tokens.output,
                        totals.cost_nano_usd]
                }));
            }
        }
    }
    fs::write("sessions.json", serde_json::to_vec(&sessions)?)?;
    Ok(())
}
