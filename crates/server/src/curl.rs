//! Outgoing HTTP requests. Keep the entire request off the command line and curl's diagnostics
//! out of logs. Only its three-digit HTTP status comes back.
use std::env;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use axum::http::StatusCode;
use thiserror::Error;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use url::Url;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub(crate) enum SendError {
    #[error("scry couldn't find curl, so install curl on the machine running scry.")]
    Missing,
    #[error(
        "scry couldn't connect to it. Check the address, that the service runs, and that this machine trusts its certificate."
    )]
    Connect,
    #[error(
        "This machine trusts no certificates, so scry can't use an https address. Install its ca-certificates package."
    )]
    NoCertificates,
    #[error("It didn't answer within {} seconds. Check that the service runs.", TIMEOUT.as_secs())]
    TimedOut,
    #[error("scry shut down before the service answered.")]
    Shutdown,
    #[error("{}", refusal_text(*.0))]
    Refused(StatusCode),
}

pub(crate) fn executable() -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("curl"))
        .find(|file| {
            file.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

// No Debug: the URL, headers and body can all hold secrets.
pub(crate) struct Request(String);

impl Request {
    pub(crate) fn post(url: &Url, body: &str) -> Self {
        let mut request = Self::new(url, "POST");
        // data-raw, unlike data or data-binary, never treats a leading @ as a file name.
        request.option("data-raw", body);
        request
    }

    pub(crate) fn put(url: &Url) -> Self {
        Self::new(url, "PUT")
    }

    fn new(url: &Url, method: &str) -> Self {
        let mut request = Self(String::new());
        request.option("request", method);
        request.option("url", url.as_str());
        request
    }

    pub(crate) fn json(url: &Url, body: &serde_json::Value) -> Self {
        Self::post(url, &body.to_string()).header("Content-Type", "application/json")
    }

    pub(crate) fn header(mut self, name: &'static str, value: &str) -> Self {
        let value = value.replace(char::is_control, "");
        self.option("header", &format!("{name}: {value}"));
        self
    }

    // A quoted curl config value supports only these escapes plus tab and vertical tab.
    // No C string can represent NUL. Replace it before curl reads a truncated config line.
    fn option(&mut self, name: &str, value: &str) {
        self.0.push_str(name);
        self.0.push_str(" = \"");
        for c in value.chars() {
            match c {
                '\\' => self.0.push_str("\\\\"),
                '"' => self.0.push_str("\\\""),
                '\r' => self.0.push_str("\\r"),
                '\n' => self.0.push_str("\\n"),
                '\0' => self.0.push('\u{fffd}'),
                _ => self.0.push(c),
            }
        }
        self.0.push_str("\"\n");
    }

    pub(crate) async fn send(self, cancel: &CancellationToken) -> Result<(), SendError> {
        let mut command = Command::new(executable().ok_or(SendError::Missing)?);
        command.env_clear();
        for name in ["SSL_CERT_FILE", "SSL_CERT_DIR", "CURL_CA_BUNDLE"] {
            if let Some(path) = env::var_os(name) {
                command.env(name, path);
            }
        }
        let mut child = command
            .args([
                "-q",
                "--silent",
                "--globoff",
                "--proto",
                "=http,https",
                "--proxy",
                "",
                "--connect-timeout",
                "4",
                "--max-time",
                &TIMEOUT.as_secs().to_string(),
                "--max-filesize",
                "65536",
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                "--header",
                "User-Agent:",
                "--config",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| SendError::Missing)?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let run = async {
            stdin.write_all(self.0.as_bytes()).await?;
            drop(stdin);
            let mut status = [0; 3];
            let exit = child.wait().await?;
            let read = stdout.read_exact(&mut status).await;
            Ok::<_, std::io::Error>((
                exit.code(),
                read.ok().and_then(|_| StatusCode::from_bytes(&status).ok()),
            ))
        };
        let result = cancel
            .run_until_cancelled(tokio::time::timeout(TIMEOUT, run))
            .await;
        if let Some(Ok(Ok((code, status)))) = result {
            tracing::debug!(?code, ?status, "curl finished");
            return match (code, status) {
                // The receiver already acknowledged the request if only its body was too large.
                (Some(0 | 63), Some(status)) if status.is_success() => Ok(()),
                (Some(0 | 63), Some(status)) => Err(SendError::Refused(status)),
                (Some(28), _) => Err(SendError::TimedOut),
                (Some(77), _) => Err(SendError::NoCertificates),
                _ => Err(SendError::Connect),
            };
        }
        // kill waits for the child too, including when shutdown interrupts a blocked stdin write.
        let _ = child.kill().await;
        Err(match result {
            None => SendError::Shutdown,
            Some(Err(_)) => SendError::TimedOut,
            Some(Ok(_)) => SendError::Connect,
        })
    }
}

/// What a person can do about an answer of `status`.
fn refusal_text(status: StatusCode) -> String {
    let code = status.as_u16();
    match code {
        300..=399 => format!(
            "It redirects to another address (status {code}), which scry doesn't follow. Save that address instead."
        ),
        401 | 403 => {
            format!("It refused access (status {code}). Check the address and any token in it.")
        }
        404 | 410 => format!(
            "It has nothing at this address (status {code}). Copy the address again from the service."
        ),
        429 => {
            format!(
                "It takes no more messages for now (status {code}). Try again in a few minutes."
            )
        }
        500..=599 => format!("The service failed (status {code}). Try again in a few minutes."),
        _ => format!("It refused the message (status {code}). Check the address and the service."),
    }
}
