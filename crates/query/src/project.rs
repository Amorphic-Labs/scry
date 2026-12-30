//! The one rule for a session's repository, its project, which every reader of projects reads it
//! through.

use std::fmt::Write as _;

use crate::{Param, ParamValue};

/// A repository remote's canonical host/path identity, from `column`, a remote's URL; null when it
/// isn't a network remote. Read with [`project_params`] bound.
///
/// Only recognized network remotes qualify; transport, credentials and default ports are not
/// identity. Paths are in lowercase, since GitHub's owner and name are case-insensitive, and
/// retain escaped separators. Nothing is inferred from working folders.
pub fn project_sql(column: &str) -> String {
    // One-element maps bind intermediate values without repeating the parsing expression.
    // SCP remotes first become SSH URLs; backslashes, whitespace and URL helper syntax never
    // qualify as repository paths. A URL's query and fragment are not part of its identity.
    format!(
        r"arrayMap(remote -> arrayMap(parts -> arrayMap(port ->
            if(empty(parts) OR (parts[3] != '' AND
                (port = '' OR length(port) > 5 OR toUInt32OrZero(port) > 65535)), NULL,
                nullIf(concat(lower(parts[2]),
                    if(parts[3] = '' OR
                        (lower(parts[1]) = 'https' AND port = '443') OR
                        (lower(parts[1]) = 'http' AND port = '80') OR
                        (lower(parts[1]) = 'ssh' AND port = '22') OR
                        (lower(parts[1]) = 'git' AND port = '9418'), '', concat(':', port)),
                    lower(replaceRegexpOne(replaceRegexpOne(parts[4], '/+$', ''), '\\.git$', ''))), '')),
            [replaceRegexpOne(parts[3], '^0+', '')])[1],
            [extractGroups(replaceRegexpOne(remote, unhex({{project_scp_hex:String}}),
                'ssh://\\1/\\2'), unhex({{project_url_hex:String}}))])[1],
            [ifNull({column}, '')])[1]"
    )
}

/// The parameters [`project_sql`] reads: its patterns, as hex.
///
/// Bind regex bytes so the Rust client's positional-placeholder parser never reads its `?`.
/// Hex also keeps backslashes out of parameters, which the HTTP test reader passes verbatim
/// while the Rust client escapes them. Both readers therefore evaluate identical regex bytes.
pub fn project_params() -> [Param; 2] {
    [
        (
            "project_scp_hex",
            r"^((?:[^/@:\s]+@)?[A-Za-z0-9][A-Za-z0-9.-]+):([^/:\\\s][^\\\s]*)$",
        ),
        (
            "project_url_hex",
            r"(?i)^(https?|git|ssh)://(?:[^/@\s]+@)?(\[[0-9a-f:.]+\]|[a-z0-9][a-z0-9.-]*)(?::([0-9]+))?(/[^\\\s?#]+)/*(?:[?#][^\s]*)?$",
        ),
    ]
    .map(|(name, pattern)| {
        let mut hex = String::with_capacity(pattern.len() * 2);
        for byte in pattern.bytes() {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
        }
        Param::new(name, ParamValue::Text(hex))
    })
}
