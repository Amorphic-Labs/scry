//! `scry export`: a session as Markdown, or the sessions or usage of a range as CSV, from the
//! running server to standard output, so a redirect names the file.

use std::io::{self, ErrorKind, Write};

use anyhow::{Context as _, bail};
use clap::Parser;
use scry_sanitizer::Placeholder;
use scry_server::{Export, SignInKey};

use crate::eprint;
use crate::loopback::{exchange, get, read_answer, refusal, unreachable};
use crate::terminal::{Failure, Next};

fn formats() -> Next {
    Next::run("", "scry export --help", " lists the formats and examples")
}

#[derive(Debug, thiserror::Error)]
#[error("the server's answer ended after {received} of {length} bytes")]
struct ShortExport {
    received: usize,
    length: usize,
}

/// `scry export`'s arguments: what to export, in which format, over which range.
#[derive(Clone, Debug, Parser)]
#[command(
    after_help = "Examples:\n  scry export 3f2a9c81 --markdown > session.md\n  \
                  scry export sessions --csv --from 2026-12-01 > sessions.csv\n  \
                  scry export usage --csv --from 90d > usage.csv"
)]
pub(crate) struct ExportArgs {
    /// `sessions`, `usage` (tokens and cost by day, agent and model), or one session's id: as scry
    /// or the agent shows it, or the start of it.
    what: String,
    #[command(flatten)]
    format: Format,
    /// The start of the range: a day such as `2026-12-31`, an age such as `90d` or a time with an
    /// offset; 30 days ago when left out.
    #[arg(long, conflicts_with = "markdown")]
    from: Option<String>,
    /// The end of the range, in the same forms; now when left out. A day counts in full.
    #[arg(long, conflicts_with = "markdown")]
    to: Option<String>,
}

#[derive(Clone, Copy, Debug, Parser)]
#[group(required = true, multiple = false)]
struct Format {
    /// Write one session's conversation as Markdown.
    #[arg(long)]
    markdown: bool,
    /// Write `sessions` or `usage` as CSV.
    #[arg(long)]
    csv: bool,
}

impl ExportArgs {
    /// What to ask the server for; refused when the format doesn't fit.
    fn export(self) -> anyhow::Result<Export> {
        let Self {
            what,
            format: Format { markdown, csv: _ },
            from,
            to,
        } = self;
        match (what.as_str(), markdown) {
            ("sessions", false) => Ok(Export::Sessions { from, to }),
            ("usage", false) => Ok(Export::Usage { from, to }),
            ("sessions", true) => bail!(Failure::new("`sessions` exports as `--csv`", formats())),
            ("usage", true) => bail!(Failure::new("`usage` exports as `--csv`", formats())),
            (_, true) => Ok(Export::Session(what)),
            (_, false) => bail!(Failure::new(
                "one session exports as `--markdown`",
                formats()
            )),
        }
    }
}

/// Prints what `args` name from the server on `port`, then says on standard error how many secrets
/// it holds masked.
pub(crate) async fn export(port: u16, key: &SignInKey, args: ExportArgs) -> anyhow::Result<()> {
    let masked = write_export(port, key, args, io::stdout()).await?;
    eprint(format_args!("{masked} secrets stay masked in this export"));
    Ok(())
}

/// Writes what `args` name, from the server on `port`, to `output`, and returns how many secrets
/// it holds masked. Fails, with nothing written, when the server refuses or its answer is cut
/// short.
async fn write_export(
    port: u16,
    key: &SignInKey,
    args: ExportArgs,
    mut output: impl Write,
) -> anyhow::Result<usize> {
    let path = args.export()?.path();
    let response = exchange(port, get(&path, Some(key)).as_bytes())
        .await
        .with_context(|| unreachable(port))?;
    let (status, body) = read_answer(&response)?;
    if status != 200 {
        return Err(refusal("export", status, body, formats()));
    }
    if let Some(length) = content_length(&response)
        && length != body.len()
    {
        bail!(Failure::of(
            ShortExport {
                received: body.len(),
                length
            },
            Next::look_at_scry()
        ));
    }
    match output
        .write_all(body.as_bytes())
        .and_then(|()| output.flush())
    {
        // A reader such as `head` takes what it wants and leaves.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => {}
        written => written.with_context(|| {
            Failure::new(
                "cannot write the export",
                Next::run("", "df -h", " shows the space left"),
            )
        })?,
    }
    Ok(Placeholder::find_all(body).count())
}

/// The body length an HTTP response's head declares.
fn content_length(response: &str) -> Option<usize> {
    response
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    /// The first line of the request `scry export`'s `words` send, and what they write or why
    /// they fail when the server answers `response`.
    async fn exported(words: &[&str], response: &'static str) -> (String, anyhow::Result<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let port = listener.local_addr().expect("a bound address").port();
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.expect("accepts");
            let mut sent = vec![0; 4096];
            let n = connection.read(&mut sent).await.expect("reads the request");
            connection
                .write_all(response.as_bytes())
                .await
                .expect("answers");
            let sent = String::from_utf8_lossy(&sent[..n]).into_owned();
            sent.lines().next().unwrap_or_default().to_owned()
        });
        let args = ExportArgs::try_parse_from([&["export"], words].concat()).expect("parses");
        let mut output = Vec::new();
        let result = write_export(port, &SignInKey::new("synthetic-key"), args, &mut output).await;
        let text = String::from_utf8(output).expect("UTF-8");
        (
            server.await.expect("the server task ends"),
            result.map(|masked| format!("{masked} masked: {text}")),
        )
    }

    #[tokio::test]
    async fn each_export_asks_its_own_route_and_writes_the_answer_as_it_is() {
        let answer = "HTTP/1.0 200 OK\r\nContent-Length: 23\r\n\r\na\r\n[secret:some-rule:0]";
        for (words, request) in [
            (
                &["3f2a", "--markdown"][..],
                "GET /api/v0/sessions/3f2a/markdown HTTP/1.0",
            ),
            (
                &["sessions", "--csv", "--from", "2026-12-01"],
                "GET /api/v0/sessions.csv?from=2026-12-01 HTTP/1.0",
            ),
            (
                &["usage", "--csv", "--from", "90d", "--to", "1d"],
                "GET /api/v0/usage.csv?from=90d&to=1d HTTP/1.0",
            ),
        ] {
            let (sent, written) = exported(words, answer).await;
            assert_eq!(sent, request);
            let written = written.expect("an export");
            assert_eq!(written, "1 masked: a\r\n[secret:some-rule:0]", "{words:?}");
        }
    }

    #[tokio::test]
    async fn a_refusal_and_an_answer_cut_short_write_nothing_and_say_why() {
        for (answer, says) in [
            (
                "HTTP/1.0 404 Not Found\r\n\r\n{\"title\":\"Not found\",\"detail\":\"no session's id starts with `3f`\"}",
                "no session's id starts with `3f`",
            ),
            (
                "HTTP/1.0 200 OK\r\ncontent-length: 9\r\n\r\n# Half",
                "ended after 6 of 9 bytes",
            ),
        ] {
            let (_, written) = exported(&["3f", "--markdown"], answer).await;
            let error = written.expect_err("a failure").to_string();
            assert!(error.contains(says), "{error}");
        }
    }

    #[test]
    fn a_format_that_doesnt_fit_is_refused_with_the_one_that_does() {
        for (words, says) in [
            (["sessions", "--markdown"], "`--csv`"),
            (["3f2a", "--csv"], "`--markdown`"),
        ] {
            let args = ExportArgs::try_parse_from([&["export"], &words[..]].concat());
            let error = args.expect("parses").export().expect_err("a refusal");
            assert!(error.to_string().contains(says), "{error}");
        }
        for words in [
            &["3f2a"][..],
            &["3f2a", "--markdown", "--csv"],
            &["3f2a", "--markdown", "--from", "1d"],
        ] {
            let args = ExportArgs::try_parse_from([&["export"], words].concat());
            assert!(args.is_err(), "{words:?}");
        }
    }
}
