//! Embeds the feature's ClickHouse migrations, the `.sql` files of `migrations/` sorted by name,
//! as the list `lib.rs` includes from `migrations.rs`.

include!("../../schema/build/embed_migrations.rs");

fn main() {
    embed_migrations("migrations", "migrations.rs");
}
