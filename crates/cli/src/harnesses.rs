//! `scry harnesses`: each harness scry reads and the settings to add for it, as the running
//! server's `GET /api/v0/harnesses` reports them. It changes nothing.

use std::fmt;
use std::time::Duration;

use anyhow::{Context as _, bail};
use scry_server::{HarnessInstall, HarnessList, HarnessStatus, SettingsEdit, SignInKey};

use crate::loopback::{exchange, failure, get, parse_response};
use crate::print;

/// How long the server may take to answer: it runs each harness's `--version` in turn, for up to
/// 5 s each.
const DETECTION_TIMEOUT: Duration = Duration::from_secs(60);

/// How `scry harnesses` prints the server's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// For a person to read.
    Text,
    /// The API's JSON body as it came, for a program.
    Json,
}

/// Prints what the server on `port` found of each harness, and the text to add to its settings.
/// Fails when the server doesn't answer, naming how to start it.
pub(crate) async fn harnesses(port: u16, key: &SignInKey, format: Format) -> anyhow::Result<()> {
    let request = get("/api/v0/harnesses", Some(key));
    let response = tokio::time::timeout(DETECTION_TIMEOUT, exchange(port, request.as_bytes()))
        .await
        .with_context(|| {
            format!(
                "the server didn't answer within {} s",
                DETECTION_TIMEOUT.as_secs()
            )
        })?
        .with_context(|| {
            format!("cannot reach the server's port {port}: start it with `scry up`")
        })?;
    let Some((status, body)) = parse_response(&response) else {
        bail!("the server's answer isn't an HTTP response");
    };
    if status != 200 {
        let problem = serde_json::from_str(body).context("the server's problem doesn't parse")?;
        bail!("{}", failure("harness check", status, &problem));
    }
    match format {
        Format::Json => print(format_args!("{body}\n")),
        Format::Text => {
            let list = serde_json::from_str(body).context("the server's harnesses don't parse")?;
            print(listing(&list));
        }
    }
    Ok(())
}

/// What `scry harnesses` prints for `list`: one paragraph a harness, and under it each file to
/// change with the exact text to add.
fn listing(list: &HarnessList) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| {
        for (index, harness) in list.harnesses.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write_harness(f, harness)?;
        }
        Ok(())
    })
}

fn write_harness(f: &mut fmt::Formatter<'_>, harness: &HarnessStatus) -> fmt::Result {
    let HarnessStatus {
        harness,
        install,
        settings,
        plan,
        streams: _,
    } = harness;
    let HarnessInstall::Found { binary, version } = install else {
        return writeln!(f, "{harness}: not on scry's PATH");
    };
    let version = version.as_ref().map_or("unknown", |version| &version.text);
    writeln!(f, "{harness}: {binary}, version {version}")?;

    let setting_count = settings.len();
    let on_count = settings.iter().filter(|setting| setting.is_on).count();
    if setting_count == 0 {
        return writeln!(f, "  No setting that scry can check.");
    }
    writeln!(f, "  {on_count} of {setting_count} settings are on.")?;
    for SettingsEdit { file, text } in plan {
        writeln!(
            f,
            "  Merge this into {file}, keeping what it already holds:\n\n{}",
            text.trim_end()
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn a_harness_with_settings_off_shows_the_file_and_the_text_to_add() {
        let list: HarnessList = serde_json::from_value(json!({ "harnesses": [
            {
                "harness": "claude-code",
                "install": {
                    "kind": "found",
                    "binary": "/usr/bin/claude",
                    "version": { "text": "2.1.0", "is_untested": false },
                },
                "settings": [
                    { "key": "OTEL_LOGS_EXPORTER", "is_on": true },
                    { "key": "OTEL_TRACES_EXPORTER", "is_on": false },
                ],
                "plan": [{
                    "file": "/srv/person/.claude/settings.json",
                    "text": "{\n  \"env\": { \"OTEL_TRACES_EXPORTER\": \"otlp\" }\n}\n",
                }],
                "streams": [],
            },
            {
                "harness": "codex",
                "install": { "kind": "absent" },
                "settings": [{ "key": "otel.exporter", "is_on": false }],
                "plan": [],
                "streams": [],
            },
            {
                "harness": "grok-build",
                "install": { "kind": "found", "binary": "/usr/bin/grok", "version": null },
                "settings": [],
                "plan": [],
                "streams": [],
            },
        ] }))
        .expect("the API's shape");

        assert_eq!(
            listing(&list).to_string(),
            "\
claude-code: /usr/bin/claude, version 2.1.0
  1 of 2 settings are on.
  Merge this into /srv/person/.claude/settings.json, keeping what it already holds:

{
  \"env\": { \"OTEL_TRACES_EXPORTER\": \"otlp\" }
}

codex: not on scry's PATH

grok-build: /usr/bin/grok, version unknown
  No setting that scry can check.
"
        );
    }

    #[tokio::test]
    async fn a_refusal_names_the_servers_reason() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let port = listener.local_addr().expect("a bound address").port();
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.expect("accepts");
            let mut request = [0; 1024];
            let length = connection.read(&mut request).await.expect("reads");
            let body = r#"{"title":"Unavailable","detail":"scry is stopping"}"#;
            let answer = format!("HTTP/1.1 503 Service Unavailable\r\n\r\n{body}");
            connection
                .write_all(answer.as_bytes())
                .await
                .expect("answers");
            String::from_utf8_lossy(&request[..length]).into_owned()
        });
        let key = SignInKey::new("synthetic-key");
        let refused = harnesses(port, &key, Format::Text)
            .await
            .expect_err("a refusal is an error");
        assert!(
            refused.to_string().contains("scry is stopping"),
            "{refused:#}"
        );
        let request = server.await.expect("the server task ends");
        assert!(
            request.starts_with("GET /api/v0/harnesses HTTP/1.0\r\n"),
            "{request}"
        );
    }
}
