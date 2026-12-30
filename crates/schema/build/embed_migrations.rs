// The build step that embeds an owner's ClickHouse migrations. Each owner's `build.rs` includes
// this file with `include!` and calls `embed_migrations`; `scry-schema`'s tests include it too, to
// test which files it embeds.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// Writes `out_file` in `OUT_DIR`: a `&[Migration]` list with one entry per migration file of
/// `folder`, relative to the crate, in name order. Cargo reruns the build when the folder changes.
fn embed_migrations(folder: &str, out_file: &str) {
    println!("cargo::rerun-if-changed={folder}");
    let dir = Path::new(&env::var("CARGO_MANIFEST_DIR").expect("cargo sets it")).join(folder);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("the migrations folder is readable")
        .map(|entry| entry.expect("a readable entry"))
        .filter(|entry| entry.file_type().expect("a readable entry").is_file())
        .map(|entry| entry.path())
        .filter(|path| is_migration_file(path))
        .collect();
    files.sort();
    let mut list = String::from("&[\n");
    for path in &files {
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("a UTF-8 file name");
        // The text and not `include_str!` of its path, so the crate builds the same in every
        // checkout. A string's `Debug` form is a Rust string literal, quoted and escaped.
        let sql = fs::read_to_string(path).expect("a UTF-8 migration");
        writeln!(list, "    Migration {{ name: {name:?}, sql: {sql:?} }},")
            .expect("writes to a String");
    }
    list.push(']');
    let out = Path::new(&env::var("OUT_DIR").expect("cargo sets it")).join(out_file);
    fs::write(out, list).expect("the build folder is writable");
}

/// Whether the file at `path` is a migration by its name: a `.sql` file that isn't hidden, which
/// leaves out an editor's lock, swap and backup files and any other file beside the migrations.
fn is_migration_file(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "sql")
        && path
            .file_name()
            .is_some_and(|name| !name.as_encoded_bytes().starts_with(b"."))
}
