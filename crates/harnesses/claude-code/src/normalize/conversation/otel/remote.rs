//! The repository remote a `user_prompt` event's `vcs.repository.url.full` states, without its
//! credentials. Claude Code reads its own remote without them, but a value set through
//! `OTEL_RESOURCE_ATTRIBUTES` overrides that one as written.

/// `remote` without its user and password, for an `https` or `http` remote with a plain host
/// (`https://<host>[:<port>]/<path>`, the form Claude Code writes); `None` for any other form,
/// for a query or fragment, which can carry a token, and for a user that could end at more than
/// one `@`.
pub(super) fn sanitized(remote: &str) -> Option<Box<str>> {
    // Claude Code 2.1.325 refuses a value with a byte below 33 or above 126, and a query, fragment
    // or backslash can hide a token or a user.
    if !remote
        .bytes()
        .all(|byte| (33..=126).contains(&byte) && !b"?#\\".contains(&byte))
    {
        return None;
    }
    let (scheme, address) = ["https://", "http://"]
        .into_iter()
        .find_map(|scheme| Some((scheme, remote.strip_prefix(scheme)?)))?;

    // The URL standard ends the authority at the first `/` and git takes a user up to the last
    // `@`, so a user holding a `/`, or a second `@`, is refused rather than read one way.
    let address = match address.split_once('@') {
        Some((user, rest)) if !user.contains('/') && !rest.contains('@') => rest,
        Some(_) => return None,
        None => address,
    };
    let authority = &address[..address.find('/').unwrap_or(address.len())];
    let (host, port) = authority
        .split_once(':')
        .map_or((authority, None), |(host, port)| (host, Some(port)));
    let is_host = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte));
    let is_port =
        port.is_none_or(|port| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()));
    (is_host && is_port).then(|| format!("{scheme}{address}").into())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// `user`, then `password`, then `rest`, as a remote's userinfo and host joins them, built at
    /// run time so no secret scanner flags the synthetic credentials.
    fn with_password(user: &str, password: &str, rest: &str) -> String {
        format!("{user}:{password}@{rest}")
    }

    #[test]
    fn a_remote_keeps_its_host_and_path_and_loses_its_credentials() {
        let cases = [
            // Claude Code's own form, kept as written.
            (
                "https://github.com/acme/notes".to_owned(),
                Some("https://github.com/acme/notes"),
            ),
            (
                "https://github.com/acme/notes.git".to_owned(),
                Some("https://github.com/acme/notes.git"),
            ),
            (
                "http://git.example.com:8080/org/repo".to_owned(),
                Some("http://git.example.com:8080/org/repo"),
            ),
            (
                "https://git.example.com".to_owned(),
                Some("https://git.example.com"),
            ),
            // A user, with or without a password, is dropped.
            (
                "https://token@gitlab.example.com/org/repo".to_owned(),
                Some("https://gitlab.example.com/org/repo"),
            ),
            (
                with_password(
                    "https://alice",
                    "secret-token",
                    "gitlab.example.com/org/repo",
                ),
                Some("https://gitlab.example.com/org/repo"),
            ),
            (
                with_password(
                    "https://alice%40example.com",
                    "secret%3Atoken",
                    "host:443/x",
                ),
                Some("https://host:443/x"),
            ),
            // A user that the URL standard and git would end apart.
            (with_password("https://alice", "pa/ss", "host/x"), None),
            (with_password("https://alice", "p@ss", "host/x"), None),
            ("https://host/org/repo@v2".to_owned(), None),
            // A query, fragment or backslash, which can hide a token or a user.
            ("https://host/org/repo?private_token=abc".to_owned(), None),
            ("https://host?x=alice@evil/x".to_owned(), None),
            ("https://host/x#frag".to_owned(), None),
            ("https://host\\@evil/x".to_owned(), None),
            // Another scheme or form.
            ("ssh://git@github.com/org/repo.git".to_owned(), None),
            ("git@github.com:org/repo.git".to_owned(), None),
            ("file:///srv/repo.git".to_owned(), None),
            ("HTTPS://github.com/acme/notes".to_owned(), None),
            ("https://[::1]/repo".to_owned(), None),
            // No host, a bad port, or a byte Claude Code never sends.
            (String::new(), None),
            ("https://".to_owned(), None),
            ("https:///org/repo".to_owned(), None),
            ("https://token@/org/repo".to_owned(), None),
            ("https://host:/x".to_owned(), None),
            ("https://host:notaport/x".to_owned(), None),
            ("https://host/dir name/repo".to_owned(), None),
            ("https://hóst/x".to_owned(), None),
        ];
        for (remote, expected) in cases {
            assert_eq!(sanitized(&remote).as_deref(), expected, "{remote}");
        }
    }

    proptest! {
        #[test]
        fn any_remote_sanitizes_or_is_rejected_without_a_panic(remote in ".*") {
            let _ = sanitized(&remote);
        }
    }
}
