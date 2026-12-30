//! Rebuilds the server when the web app's build output changes, which `rust-embed` embeds in a
//! release build: it tracks only the files it embedded, so an app built after the server, or a
//! file added to it, would otherwise leave the binary with the old app or none. Until the app
//! is built once, its folder is missing and cargo reruns this script on every build, which
//! rebuilds the server (about 2 s).

fn main() {
    println!("cargo::rerun-if-changed=../../web/apps/app/dist/client");
}
