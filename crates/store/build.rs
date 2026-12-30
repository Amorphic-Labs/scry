//! Embeds the ClickHouse migrations, the `.sql` files of `migrations/clickhouse` sorted by name,
//! as the list `migrate.rs` includes from `clickhouse_migrations.rs`, and rebuilds the store when
//! a migration of either store is added: `sqlx::migrate!`, which embeds the Postgres ones, tracks
//! only the files it found, so a new one would otherwise be missing until something else rebuilt
//! the crate.

include!("../schema/build/embed_migrations.rs");

fn main() {
    println!("cargo::rerun-if-changed=migrations/postgres");
    embed_migrations("migrations/clickhouse", "clickhouse_migrations.rs");
}
