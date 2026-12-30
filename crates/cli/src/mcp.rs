//! `scry mcp`: the running server's MCP endpoint over standard input and output, for a harness to
//! start. It sends the sign-in key with each message, so no harness's settings hold the key.

use std::fmt::Write as _;
use std::io;
use std::sync::Arc;

use scry_server::SignInKey;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::Mutex;
use tokio_util::task::TaskTracker;

use crate::loopback::{exchange, parse_response};

/// One JSON-RPC message of a harness, as far as passing it on needs it.
#[derive(Debug, Deserialize)]
struct Message {
    /// Absent in a notification, which takes no answer.
    id: Option<Value>,
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Value,
}

/// Passes each message on `input`, one a line, on to the server on `port` and writes its answers to
/// `output`, each as soon as it comes, until `input` ends.
pub(crate) async fn mcp(
    port: u16,
    key: SignInKey,
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Send + Unpin + 'static,
) -> io::Result<()> {
    let output = Arc::new(Mutex::new(output));
    let answering = TaskTracker::new();
    let mut version = None;
    let mut lines = BufReader::new(input).lines();
    while let Some(line) = lines.next_line().await? {
        let message = match serde_json::from_str::<Message>(&line) {
            Ok(message) => message,
            Err(error) => {
                write(&output, &failure(&Value::Null, -32700, &error.to_string())).await?;
                continue;
            }
        };
        if message.method == "initialize" {
            // The answer names the protocol version every later message declares, and a client
            // sends none before it has the answer.
            if let Some(answer) = answer(port, &key, None, &message, &line).await {
                version = negotiated_version(&answer);
                write(&output, &answer).await?;
            }
            continue;
        }
        let (output, key, version) = (Arc::clone(&output), key.clone(), version.clone());
        answering.spawn(async move {
            if let Some(answer) = answer(port, &key, version.as_deref(), &message, &line).await
                && let Err(error) = write(&output, &answer).await
            {
                tracing::warn!(%error, "cannot write an answer");
            }
        });
    }
    answering.close();
    answering.wait().await;
    Ok(())
}

async fn write(output: &Mutex<impl AsyncWrite + Unpin>, answer: &str) -> io::Result<()> {
    let mut output = output.lock().await;
    output.write_all(format!("{answer}\n").as_bytes()).await?;
    output.flush().await
}

/// The server's answer to `message`, whose text is `line`, as one line of JSON-RPC: an error that
/// says why when the server gives none, and `None` for a notification.
async fn answer(
    port: u16,
    key: &SignInKey,
    version: Option<&str>,
    message: &Message,
    line: &str,
) -> Option<String> {
    let request = request(port, key, version, message, line);
    let refusal = match exchange(port, request.as_bytes()).await {
        Err(error) => {
            format!("cannot reach scry's port {port} ({error}): start it with `scry up`")
        }
        // The server answers with one JSON document, never an event stream, since no tool of
        // scry's sends anything before its answer.
        Ok(response) => match parse_response(&response) {
            None => "scry's answer isn't an HTTP response".to_owned(),
            Some((202, _)) => return None,
            Some((_, body)) if is_json_rpc(body) => return Some(body.trim().to_owned()),
            Some((status, body)) => format!("scry refused the message ({status}): {body}"),
        },
    };
    let id = message.id.as_ref()?;
    Some(failure(id, -32000, &refusal))
}

/// The whole HTTP/1.0 request that posts `line`, the text of `message`, to the MCP endpoint, with
/// the headers the protocol copies from the message.
fn request(
    port: u16,
    key: &SignInKey,
    version: Option<&str>,
    message: &Message,
    line: &str,
) -> String {
    let Message {
        id: _,
        method,
        params,
    } = message;
    let own_version = params
        .pointer("/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str);
    let name = params.get("name").or_else(|| params.get("uri"));
    let mut request = format!(
        "POST /mcp HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\n",
        key.expose(),
        line.len(),
    );
    for (header, value) in [
        ("MCP-Protocol-Version", own_version.or(version)),
        ("Mcp-Method", Some(method.as_str())),
        ("Mcp-Name", name.and_then(Value::as_str)),
    ] {
        // Any other text could end the header early; the server says which one it misses.
        if let Some(value) = value.filter(|value| value.bytes().all(|byte| byte.is_ascii_graphic()))
        {
            write!(request, "{header}: {value}\r\n").expect("writing to a String");
        }
    }
    request + "\r\n" + line
}

fn is_json_rpc(body: &str) -> bool {
    serde_json::from_str::<Value>(body).is_ok_and(|body| body.get("jsonrpc").is_some())
}

fn negotiated_version(answer: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(answer).ok()?;
    Some(
        answer
            .pointer("/result/protocolVersion")?
            .as_str()?
            .to_owned(),
    )
}

/// A JSON-RPC error answer to the message `id`.
fn failure(id: &Value, code: i32, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;

    use super::*;

    /// What `mcp` writes for `messages` when a server answers them in turn with `responses`, and
    /// the requests that server read.
    async fn bridged(messages: &[Value], responses: Vec<String>) -> (Vec<Value>, Vec<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let port = listener.local_addr().expect("a bound address").port();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (mut connection, _) = listener.accept().await.expect("accepts");
                let mut request = vec![0; 8192];
                let read = connection.read(&mut request).await.expect("reads");
                requests.push(String::from_utf8_lossy(&request[..read]).into_owned());
                connection
                    .write_all(response.as_bytes())
                    .await
                    .expect("answers");
            }
            requests
        });
        let input = messages.iter().map(Value::to_string).collect::<Vec<_>>();
        let input = input.join("\n");
        let (mut read, written) = tokio::io::duplex(1 << 16);
        mcp(
            port,
            SignInKey::new("synthetic-key"),
            input.as_bytes(),
            written,
        )
        .await
        .expect("the input ends");
        let mut output = String::new();
        read.read_to_string(&mut output).await.expect("reads");
        let answers = output
            .lines()
            .map(|line| serde_json::from_str(line).expect("one JSON document a line"))
            .collect();
        (answers, server.await.expect("the server task ends"))
    }

    fn ok(body: &Value) -> String {
        format!("HTTP/1.0 200 OK\r\ncontent-type: application/json\r\n\r\n{body}")
    }

    #[tokio::test]
    async fn a_call_carries_the_key_and_the_negotiated_version_and_gets_the_servers_answer() {
        let initialized =
            json!({"jsonrpc": "2.0", "id": 0, "result": {"protocolVersion": "2025-11-25"}});
        let answered = json!({"jsonrpc": "2.0", "id": "a", "result": {"content": []}});
        let (answers, requests) = bridged(
            &[
                json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}),
                json!({"jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": {"name": "list_sessions"}}),
            ],
            vec![ok(&initialized), ok(&answered)],
        )
        .await;
        assert_eq!(answers, [initialized, answered]);
        let call = &requests[1];
        for header in [
            "\r\nAuthorization: Bearer synthetic-key\r\n",
            "\r\nMCP-Protocol-Version: 2025-11-25\r\n",
            "\r\nMcp-Method: tools/call\r\n",
            "\r\nMcp-Name: list_sessions\r\n",
        ] {
            assert!(call.contains(header), "{header:?} is missing from {call}");
        }
    }

    #[tokio::test]
    async fn a_refusal_is_a_json_rpc_error_and_a_notification_gets_no_answer() {
        let (answers, _) = bridged(
            &[json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"})],
            vec!["HTTP/1.0 401 Unauthorized\r\n\r\n{\"title\":\"Signed out\"}".to_owned()],
        )
        .await;
        assert_eq!(answers[0]["id"], 7);
        let message = answers[0]["error"]["message"].as_str().expect("a message");
        assert!(message.contains("401"), "{message}");

        let (answers, _) = bridged(
            &[json!({"jsonrpc": "2.0", "method": "notifications/initialized"})],
            vec!["HTTP/1.0 202 Accepted\r\n\r\n".to_owned()],
        )
        .await;
        assert!(answers.is_empty(), "{answers:?}");
    }

    #[tokio::test]
    async fn a_stopped_server_is_named_with_how_to_start_it() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let port = listener.local_addr().expect("a bound address").port();
        drop(listener);
        let line = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
        let message = serde_json::from_str(line).expect("a message");
        let answer = answer(port, &SignInKey::new("synthetic-key"), None, &message, line).await;
        assert!(answer.expect("a request is answered").contains("`scry up`"));
    }

    proptest! {
        // A harness's message is untrusted text, so no part of it may add a header.
        #[test]
        fn a_message_never_adds_a_header(method in any::<String>(), name in any::<String>()) {
            let params = json!({ "name": name });
            let line = json!({ "id": 1, "method": method, "params": params }).to_string();
            let message = serde_json::from_str(&line).expect("a message");
            let request = request(1, &SignInKey::new("k"), None, &message, &line);
            let (head, body) = request.split_once("\r\n\r\n").expect("a head and a body");
            prop_assert_eq!(body, line);
            prop_assert!(head.lines().count() <= 8, "{}", head);
        }
    }
}
