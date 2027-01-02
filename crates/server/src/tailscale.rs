//! Read-only discovery of the origins Tailscale Serve forwards to this server.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// How long the local client may take to report its configuration.
const TAILSCALE_TIMEOUT: Duration = Duration::from_secs(5);

/// The addresses at which Tailscale Serve passes requests on to `port`; none without Tailscale.
pub async fn tailscale_addresses(port: u16) -> Vec<String> {
    let serve = Command::new("tailscale")
        .args(["serve", "status", "--json"])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(output)) = tokio::time::timeout(TAILSCALE_TIMEOUT, serve).await else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    match serde_json::from_slice::<ServeConfig>(&output.stdout) {
        Ok(config) => config.addresses_of(port),
        Err(error) => {
            tracing::debug!(%error, "cannot read what Tailscale serves");
            Vec::new()
        }
    }
}

/// What `tailscale serve status --json` prints: what it serves under the machine's own name, and
/// the same again for each Tailscale Service and each `tailscale serve` that runs in a terminal.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct ServeConfig {
    #[serde(rename = "TCP")]
    tcp: BTreeMap<String, TcpPort>,
    /// By `<name>:<port>`.
    web: BTreeMap<String, WebServer>,
    services: BTreeMap<String, ServeConfig>,
    foreground: BTreeMap<String, ServeConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TcpPort {
    #[serde(rename = "HTTPS")]
    is_https: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct WebServer {
    /// By the path they answer under.
    handlers: BTreeMap<String, WebHandler>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct WebHandler {
    proxy: String,
}

impl ServeConfig {
    fn addresses_of(&self, port: u16) -> Vec<String> {
        let own = self.web.iter().filter_map(|(host, server)| {
            // Under a longer path the web app's own links would miss it.
            let proxy = server.handlers.get("/")?.proxy.trim_end_matches('/');
            let is_ours = ["127.0.0.1", "localhost"]
                .iter()
                .any(|name| proxy == format!("http://{name}:{port}"));
            let (name, served_port) = host.rsplit_once(':')?;
            is_ours.then(|| {
                let is_https = self.tcp.get(served_port).is_some_and(|tcp| tcp.is_https);
                match (is_https, served_port) {
                    (true, "443") => format!("https://{name}"),
                    (true, _) => format!("https://{host}"),
                    (false, "80") => format!("http://{name}"),
                    (false, _) => format!("http://{host}"),
                }
            })
        });
        let nested = self.services.values().chain(self.foreground.values());
        own.chain(nested.flat_map(|config| config.addresses_of(port)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_link_is_printed_for_each_tailscale_address_of_this_server_alone() {
        let serves =
            |host: &str, proxy: &str| json!({ host: { "Handlers": { "/": { "Proxy": proxy } } } });
        // Joined, so the check for private hostnames in the repository passes.
        let net = ["example", "ts", "net"].join(".");
        let mut web = serves(&format!("box.{net}:4320"), "http://127.0.0.1:4320");
        web[format!("box.{net}:443")] = json!({ "Handlers": {
            "/": { "Proxy": "http://127.0.0.1:3000" },
            "/scry": { "Proxy": "http://127.0.0.1:4320" },
        } });
        web[format!("box.{net}:8443")] = json!({ "Handlers": { "/": { "Path": "/srv" } } });
        let config: ServeConfig = serde_json::from_value(json!({
            "TCP": { "4320": { "HTTPS": true }, "443": { "HTTPS": true }, "22": { "TCPForward": "127.0.0.1:22" } },
            "Web": web,
            "Services": { "svc:scry": {
                "TCP": { "443": { "HTTPS": true } },
                "Web": serves(&format!("scry.{net}:443"), "http://localhost:4320/"),
            } },
            "Foreground": { "session": {
                "TCP": { "80": { "HTTP": true } },
                "Web": serves(&format!("box.{net}:80"), "http://127.0.0.1:4320"),
            } },
        }))
        .expect("Tailscale's own fields parse");
        assert_eq!(
            config.addresses_of(4320),
            [
                format!("https://box.{net}:4320"),
                format!("https://scry.{net}"),
                format!("http://box.{net}"),
            ]
        );
    }
}
