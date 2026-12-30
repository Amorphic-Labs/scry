//! A rollout's git remote without its credentials, as Codex reads it back (`protocol/src/
//! sanitized_git_url.rs`, `SanitizedGitUrl`, at `rust-v0.165.0`). Codex writes sanitized remotes,
//! but rollouts from before it did can hold a token in `git.repository_url`.

use serde::{Deserialize, Deserializer};
use url::Url;

/// `remote` without its credentials: every username but SSH's conventional `git`, and every
/// password, with any remote-helper prefix (`hg::`) kept. A remote without one comes back as
/// written, and a URL that loses one in the URL standard's serialization. `None` for a URL that
/// doesn't parse or whose user git and the URL standard read differently, a malformed SCP-style
/// address, or a helper command line, which can hide a secret no URL parse finds.
pub(super) fn sanitized(remote: &str) -> Option<Box<str>> {
    // Remote helpers wrap another remote, so peel their `transport::` prefixes.
    let mut address = remote;
    while let Some((transport, nested)) = address.split_once("::")
        && !transport.is_empty()
        && transport
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
    {
        if address.len() == remote.len() && nested.chars().any(char::is_whitespace) {
            return None;
        }
        address = nested;
    }
    let helpers = &remote[..remote.len() - address.len()];

    // A URL, as gix reads any address holding `://`. Git takes a user up to the last `@` before
    // the path, where the URL standard's authority already ends at `?`, `#` or `\`, so an `@`
    // past one of those is a user only git sees.
    if let Some((_, after_scheme)) = address.split_once("://") {
        let before_path = &after_scheme[..after_scheme.find('/').unwrap_or(after_scheme.len())];
        if before_path
            .find(['?', '#', '\\'])
            .is_some_and(|end| before_path[end..].contains('@'))
        {
            return None;
        }
        let mut url = Url::parse(address).ok()?;
        let is_git_user = url.scheme() == "ssh" && url.username() == "git";
        if url.password().is_none() && (url.username().is_empty() || is_git_user) {
            return Some(remote.into());
        }
        url.set_password(None).ok()?;
        if !is_git_user {
            url.set_username("").ok()?;
        }
        return Some(format!("{helpers}{url}").into());
    }

    // An SCP-style `[user@]host:path`, whose `git` user is SSH's; anything else is a local path.
    let Some(authority) = address.find(':').map(|end| &address[..end]) else {
        return Some(remote.into());
    };
    let Some(at) = authority.rfind('@').filter(|_| !authority.contains('/')) else {
        return Some(remote.into());
    };
    let (user, host_and_path) = (&address[..at], &address[at + 1..]);
    if user.is_empty() {
        return None;
    }
    if user == "git" {
        return Some(remote.into());
    }
    Some(format!("{helpers}{host_and_path}").into())
}

/// An optional remote, [`sanitized`]; a remote that doesn't sanitize is none, as Codex keeps
/// the rest of a rollout whose remote it can't read.
pub(super) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<str>>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.and_then(|remote| sanitized(&remote)))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// `user`, then `password`, then `rest`, as a remote's userinfo and host joins them, built at
    /// run time so no secret scanner flags Codex's synthetic credentials.
    fn with_password(user: &str, password: &str, rest: &str) -> String {
        format!("{user}:{password}@{rest}")
    }

    /// Remotes without a password that scry reads as Codex does, with Codex's answer from running
    /// `SanitizedGitUrl` at `rust-v0.165.0` with gix-url 0.40.0 (`None` where it errs): the inputs
    /// of its own `sanitized_git_url_tests.rs`, then their neighbours.
    const CODEX_CASES: &[(&str, Option<&str>)] = &[
        (
            "https://secret-token@github.com/org/repo.git",
            Some("https://github.com/org/repo.git"),
        ),
        (
            "hg::https://example.invalid/org/repo.git",
            Some("hg::https://example.invalid/org/repo.git"),
        ),
        (
            "remote-hg::git@github.com:org/repo.git",
            Some("remote-hg::git@github.com:org/repo.git"),
        ),
        (
            "ext::sshpass -p secret-token ssh alice@example.com git-upload-pack /repo",
            None,
        ),
        (
            "https://example.invalid/org/a%2Fb%3Fc%23d.git",
            Some("https://example.invalid/org/a%2Fb%3Fc%23d.git"),
        ),
        (
            "git@github.com:org/repo.git",
            Some("git@github.com:org/repo.git"),
        ),
        (
            "ssh://git@github.com/org/repo.git",
            Some("ssh://git@github.com/org/repo.git"),
        ),
        (
            "alice@github.com:org/repo.git",
            Some("github.com:org/repo.git"),
        ),
        (
            "ssh://alice@github.com/org/repo.git",
            Some("ssh://github.com/org/repo.git"),
        ),
        (
            "https://git@github.com/org/repo.git",
            Some("https://github.com/org/repo.git"),
        ),
        (
            "git@[2001:db8::1]:org/repo.git",
            Some("git@[2001:db8::1]:org/repo.git"),
        ),
        (
            "alice@[2001:db8::1]:org/repo.git",
            Some("[2001:db8::1]:org/repo.git"),
        ),
        ("alice@[::1]:dir name/repo", Some("[::1]:dir name/repo")),
        ("alice@[::1]:repo%FF.git", Some("[::1]:repo%FF.git")),
        ("@[::1]:org/repo.git", None),
        ("git@[::1]:dir name/repo", Some("git@[::1]:dir name/repo")),
        (
            "https://github.com/org/repo.git",
            Some("https://github.com/org/repo.git"),
        ),
        ("alice@example.com:repos/https://mirror.git", None),
        ("git://alice@host/path", Some("git://host/path")),
        ("git+ssh://alice@host/x", Some("git+ssh://host/x")),
        ("ssh://alice@host:22/~/repo", Some("ssh://host:22/~/repo")),
        ("ssh://git@host:22/path", Some("ssh://git@host:22/path")),
        ("ssh://alice@[::1]/repo", Some("ssh://[::1]/repo")),
        ("ssh://alice@[::1/repo", None),
        ("https://alice@host:notaport/x", None),
        ("https://alice@ho st/x", None),
        ("1https://alice@host/x", None),
        ("https://alice@", None),
        ("https://host\\@evil/x", None),
        ("https://alice@host\\@evil/x", None),
        ("file:///srv/repo.git", Some("file:///srv/repo.git")),
        ("github.com:org/repo.git", Some("github.com:org/repo.git")),
        ("./relative:path", Some("./relative:path")),
    ];

    /// Remotes with a password that scry reads as Codex does, from the same run.
    fn codex_password_cases() -> Vec<(String, Option<&'static str>)> {
        vec![
            (
                with_password("https://alice", "secret", "github.com/org/repo.git"),
                Some("https://github.com/org/repo.git"),
            ),
            (
                with_password(
                    "https://alice%40example.com",
                    "secret%3Atoken",
                    "github.com/org/repo.git",
                ),
                Some("https://github.com/org/repo.git"),
            ),
            (
                with_password(
                    "hg::https://alice",
                    "secret",
                    "example.invalid/org/repo.git",
                ),
                Some("hg::https://example.invalid/org/repo.git"),
            ),
            (
                with_password(
                    "ext::ssh alice",
                    "secret-token",
                    "example.com git-upload-pack /repo",
                ),
                None,
            ),
            (
                with_password(
                    "https://alice",
                    "secret",
                    "example.invalid/org/a%2Fb%3Fc%23d.git",
                ),
                Some("https://example.invalid/org/a%2Fb%3Fc%23d.git"),
            ),
            (
                with_password(
                    "hg::https://alice",
                    "secret",
                    "example.invalid/org/a%2Fb.git",
                ),
                Some("hg::https://example.invalid/org/a%2Fb.git"),
            ),
            (
                with_password("ssh://git", "secret", "github.com/org/repo.git"),
                Some("ssh://git@github.com/org/repo.git"),
            ),
            (
                with_password("https://alice", "secret-token", "[invalid"),
                None,
            ),
            (
                with_password("https://oauth2", "abc/def", "gitlab.example/org/repo.git"),
                None,
            ),
            (
                with_password("hg::https://alice", "pa/ss", "github.com/org/repo.git"),
                None,
            ),
            (
                with_password("https://alice", "p@ss", "host/x"),
                Some("https://host/x"),
            ),
            (
                with_password("https://alice", "secret", "evil\\@good/x"),
                None,
            ),
            (
                with_password("ssh://alice", "secret", "host:2222/path"),
                Some("ssh://host:2222/path"),
            ),
            (
                with_password("http://alice", "secret", "[::1]/repo"),
                Some("http://[::1]/repo"),
            ),
        ]
    }

    /// One remote's answers from Codex, from the same run unless its case says otherwise, and from
    /// scry, where they differ.
    struct UnlikeCodex {
        remote: String,
        codex: Option<&'static str>,
        scry: Option<&'static str>,
    }

    /// Remotes scry reads unlike Codex: never into a credential, but into `None` where the URL
    /// standard and git disagree, into the URL standard's serialization where a URL loses one, and
    /// by one rule for every SCP-style host where Codex checks an empty user or path only for a
    /// bracketed one.
    fn unlike_codex_cases() -> Vec<UnlikeCodex> {
        let case = |remote: String, codex, scry| UnlikeCodex {
            remote,
            codex,
            scry,
        };
        vec![
            // The URL standard gives a file URL no user, so one written with a user doesn't parse.
            case(
                "file://secret-token@server/share/a%2Fb.git".to_owned(),
                Some("file://server/share/a%2Fb.git"),
                None,
            ),
            case(
                with_password("file://alice", "secret", "localhost/repo.git"),
                Some("file://localhost/repo.git"),
                None,
            ),
            case(
                with_password("file://git", "secret", "server/share/repo.git"),
                Some("file://server/share/repo.git"),
                None,
            ),
            case(
                with_password("remote-hg::file://alice", "secret", "server/share/repo.git"),
                Some("remote-hg::file://server/share/repo.git"),
                None,
            ),
            // An `@` past the URL standard's authority, which git reads as ending a user.
            case(
                "https://example.com?ref=alice@topic".to_owned(),
                Some("https://topic"),
                None,
            ),
            case(
                "ssh://host?x@evil/path".to_owned(),
                Some("ssh://evil/path"),
                None,
            ),
            case(
                "https://alice@host#frag@x".to_owned(),
                Some("https://x"),
                None,
            ),
            // A URL that loses its credential comes back serialized, not as written.
            case(
                with_password("https://alice", "secret", "Example.COM:443/Org/Repo.git"),
                Some("https://Example.COM:443/Org/Repo.git"),
                Some("https://example.com/Org/Repo.git"),
            ),
            case(
                "https://alice@host?x=1".to_owned(),
                Some("https://host?x=1"),
                Some("https://host/?x=1"),
            ),
            case(
                with_password("https://alice", "secret", "host/dir name/repo"),
                None,
                Some("https://host/dir%20name/repo"),
            ),
            // Codex rejects an empty SCP user or path only in its fallback for a bracketed host,
            // which gix can't parse; scry rejects an empty user for every host and keeps an empty
            // path. Codex's answers here are read from `sanitized_git_url.rs` at `rust-v0.165.0`
            // and gix-url 0.40.0's `parse::scp`, not run.
            case(
                "@github.com:org/repo.git".to_owned(),
                Some("github.com:org/repo.git"),
                None,
            ),
            case("alice@[::1]:".to_owned(), None, Some("[::1]:")),
        ]
    }

    #[test]
    fn a_remote_loses_its_credentials_as_codex_reads_it() {
        let plain = CODEX_CASES
            .iter()
            .map(|(remote, expected)| ((*remote).to_owned(), *expected));
        for (remote, expected) in plain.chain(codex_password_cases()) {
            assert_eq!(sanitized(&remote).as_deref(), expected, "{remote}");
        }
    }

    #[test]
    fn a_remote_codex_reads_otherwise_keeps_no_credential() {
        for UnlikeCodex {
            remote,
            codex,
            scry,
        } in unlike_codex_cases()
        {
            assert_ne!(
                codex, scry,
                "{remote} belongs in the cases read as Codex does"
            );
            assert_eq!(sanitized(&remote).as_deref(), scry, "{remote}");
        }
    }

    #[test]
    fn deeply_nested_helpers_are_peeled_without_recursion() {
        let helpers = "hg::".repeat(4_096);
        let remote = [
            &helpers,
            "https://alice",
            ":secret@",
            "example.invalid/org/repo.git",
        ]
        .concat();
        assert_eq!(
            sanitized(&remote).as_deref(),
            Some(format!("{helpers}https://example.invalid/org/repo.git").as_str())
        );
    }

    proptest! {
        #[test]
        fn any_remote_sanitizes_or_is_rejected_without_a_panic(remote in ".*") {
            let _ = sanitized(&remote);
        }
    }
}
