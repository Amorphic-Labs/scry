//! Damage with a known answer, including replies repeated in another session.

use std::path::PathBuf;

use serde_json::Value;

use crate::{CountedCall, HistoryFile, Random};

/// Cut a request and its redundant totals, preserving newlines. Return each file and one-based line.
///
/// Panics for non-JSON input. Only intact invented sessions and recordings belong here.
pub fn cut_request(
    files: &mut [HistoryFile],
    request: &CountedCall,
    random: &mut Random,
) -> Vec<(PathBuf, u64)> {
    let mut cuts = Vec::new();
    for file in files {
        let mut bytes = Vec::new();
        let mut after = None;
        for (number, line) in (1..).zip(file.bytes.split_inclusive(|b| *b == b'\n')) {
            let record: Value = serde_json::from_slice(line).expect("a whole session record");
            let payload = &record["payload"];
            let matches =
                record["type"] == "token_usage_record" && payload["response_id"] == request.id;
            if matches {
                after = payload["thread_token_usage"]["total_tokens"].as_u64();
            }
            let repeated = payload["type"] == "token_count"
                && after.is_some()
                && payload["info"]["total_token_usage"]["total_tokens"].as_u64() == after;
            if matches
                || repeated
                || record["type"] == "assistant" && record["requestId"] == request.id
            {
                let body = line.strip_suffix(b"\n").unwrap_or(line);
                let end = 1 + random.index(body.len() - 1);
                bytes.extend_from_slice(&body[..end]);
                bytes.push(b'\n');
                cuts.push((file.path.clone(), number));
            } else {
                bytes.extend_from_slice(line);
            }
        }
        file.bytes = bytes;
    }
    cuts
}
