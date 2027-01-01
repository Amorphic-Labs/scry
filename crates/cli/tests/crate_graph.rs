//! The workspace's dependency rules: harnesses, connectors and features depend only on stem
//! crates, only `scry-server` and `scry-cli` depend on `scry-store`, apart from the store's own
//! tests and the integration tests of stem and leaf crates, and `scry-known-totals` depends on no
//! other crate (AGENTS.md, Layout).

use std::path::Path;
use std::process::Command;

use serde_json::Value;

const STEM: &[&str] = &[
    "scry-schema",
    "scry-pipeline",
    "scry-sanitizer",
    "scry-count",
    "scry-query",
    "scry-platform",
];
// Compared by path components from the workspace root, so separators never matter.
const LEAF_FOLDERS: &[&str] = &["crates/harnesses", "crates/connectors", "crates/features"];
const STORE: &str = "scry-store";
const STORE_USERS: &[&str] = &["scry-server", "scry-cli"];
/// What a test expects scry to count, which must not come from scry's own code.
const KNOWN_TOTALS: &str = "scry-known-totals";

/// The workspace's `cargo metadata`, without its external crates' packages. Each package's
/// `dependencies` lists every kind: normal, dev and build.
fn metadata() -> Value {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .output()
        .expect("cargo runs");
    assert!(output.status.success(), "cargo metadata failed");
    serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON")
}

/// Each package's name with the name and kind of every dependency: `"dev"`, `"build"`, or
/// `null` for a normal one.
fn dependencies(package: &Value) -> (&str, impl Iterator<Item = (&str, &Value)>) {
    let name = package["name"].as_str().expect("a package name");
    let deps = package["dependencies"]
        .as_array()
        .expect("a dependency list")
        .iter()
        .map(|dependency| {
            let name = dependency["name"].as_str().expect("a dependency name");
            (name, &dependency["kind"])
        });
    (name, deps)
}

/// The workspace's root folder.
fn workspace_root(metadata: &Value) -> &Path {
    Path::new(
        metadata["workspace_root"]
            .as_str()
            .expect("a workspace root"),
    )
}

/// Whether `package` is a harness, connector or feature: a member under one of `LEAF_FOLDERS`.
fn is_leaf(package: &Value, root: &Path) -> bool {
    let manifest = Path::new(package["manifest_path"].as_str().expect("a manifest path"));
    let relative = manifest
        .strip_prefix(root)
        .expect("members live under the workspace root");
    LEAF_FOLDERS
        .iter()
        .any(|folder| relative.starts_with(folder))
}

#[test]
fn leaf_crates_depend_only_on_the_stem() {
    let metadata = metadata();
    let packages = metadata["packages"].as_array().expect("a package list");
    let members: Vec<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();
    let root = workspace_root(&metadata);

    let mut leaves = 0;
    let mut violations = Vec::new();
    for package in packages {
        if !is_leaf(package, root) {
            continue;
        }
        leaves += 1;
        let (name, deps) = dependencies(package);
        for (dep, kind) in deps {
            // A leaf's integration tests may run its queries against the stores, through
            // `test-util`; the store test below checks that it stays a dev-dependency.
            let is_store_test = dep == STORE && *kind == "dev";
            if members.contains(&dep) && !STEM.contains(&dep) && !is_store_test {
                violations.push(format!("{name} depends on {dep}"));
            }
        }
    }
    assert!(leaves > 0, "found no crate under {LEAF_FOLDERS:?}");
    assert!(
        violations.is_empty(),
        "leaf crates may depend only on stem crates: {violations:#?}"
    );
}

#[test]
fn only_the_server_and_cli_depend_on_the_store() {
    let metadata = metadata();
    let packages = metadata["packages"].as_array().expect("a package list");

    assert!(
        packages.iter().any(|p| p["name"] == STORE),
        "{STORE} is not a workspace member"
    );
    let root = workspace_root(&metadata);
    let mut violations = Vec::new();
    for package in packages {
        let is_leaf = is_leaf(package, root);
        let (name, deps) = dependencies(package);
        for (_, kind) in deps.filter(|(dep, _)| *dep == STORE) {
            // The store's own tests and the integration tests of stem and leaf crates run against
            // the dev stores through `test-util`; a dev-dependency never reaches a harness,
            // connector or feature build.
            let is_test_only = *kind == "dev";
            let is_allowed = STORE_USERS.contains(&name)
                || (is_test_only && (name == STORE || STEM.contains(&name) || is_leaf));
            if !is_allowed {
                violations.push(format!("{name} depends on {STORE}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "only {STORE_USERS:?} may depend on {STORE}, and the stem and leaf crates only for \
         their integration tests: {violations:#?}"
    );
}

#[test]
fn the_known_totals_depend_on_no_other_crate() {
    let metadata = metadata();
    let packages = metadata["packages"].as_array().expect("a package list");
    let members: Vec<&str> = packages.iter().filter_map(|p| p["name"].as_str()).collect();
    let package = packages
        .iter()
        .find(|package| package["name"] == KNOWN_TOTALS)
        .expect("a workspace member");

    let (_, deps) = dependencies(package);
    let shared: Vec<&str> = deps
        .map(|(dep, _)| dep)
        .filter(|dep| members.contains(dep))
        .collect();
    assert!(shared.is_empty(), "{KNOWN_TOTALS} depends on {shared:?}");
}
