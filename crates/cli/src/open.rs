//! `scry open`: links that sign a browser in to the web app, one for this machine and one for each
//! address Tailscale Serve gives the server.

use std::process::Stdio;

use anyhow::Context as _;
use scry_server::{SignInKey, tailscale_addresses};
use tokio::net::TcpStream;
use tokio::process::Command;

use crate::loopback::unreachable;
use crate::print;

/// Prints the links for the server on `port`, and opens the first on a machine with a desktop.
/// Fails when nothing listens on `port`, naming how to start it.
pub(crate) async fn open(port: u16, key: &SignInKey) -> anyhow::Result<()> {
    TcpStream::connect(("127.0.0.1", port))
        .await
        .with_context(|| unreachable(port))?;
    let link = key.link(&format!("http://127.0.0.1:{port}"));
    print(format_args!(
        "Open a link to sign that browser in. Each works for 10 minutes.\n\n  On this machine: {link}\n"
    ))?;
    for address in tailscale_addresses(port).await {
        print(format_args!("  On your tailnet: {}\n", key.link(&address)))?;
    }
    let has_desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
    if has_desktop {
        // The link is already printed, so a machine without `xdg-open` needs nothing more.
        let _ = Command::new("xdg-open")
            .arg(&link)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    Ok(())
}
