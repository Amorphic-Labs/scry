//! Seeding `prices`, `models` and `model_rules` from the price catalog built into the binary. The
//! first two only grow: a seed row is added where the catalog's value for its key and day differs
//! from the latest seed row's, so running the seed again adds nothing, and a corrected price is a
//! new row. A person's own rows are never touched. `model_rules` holds the catalog's match rules
//! alone, replaced whole, so a model is matched by the rules of the binary that runs, whatever
//! prices were seeded.

use scry_count::PriceCatalog;
use scry_query::{Param, ParamValue, Statement};
use serde_json::json;

#[test]
fn the_web_catalog_has_every_price_sent_to_postgres() {
    use serde_json::Value;

    let [prices, _] = seed_statements(scry_count::price_catalog());
    let ParamValue::Text(rows) = &prices.params()[0].value else {
        panic!("prices are seeded as JSON");
    };
    let mut seeded: Vec<Value> = serde_json::from_str(rows).expect("seed rows");
    for row in &mut seeded {
        row["origin"] = json!("seed");
    }
    let web: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../web/apps/app/dev-data/catalog/prices.json"
    ))
    .expect("web prices");
    let sorted = |rows: Vec<Value>| {
        let mut rows: Vec<_> = rows
            .into_iter()
            .map(|mut row| {
                row.sort_all_objects();
                row.to_string()
            })
            .collect();
        rows.sort_unstable();
        rows
    };
    assert_eq!(seeded.len(), web.len());
    for (seed, price) in sorted(seeded).iter().zip(sorted(web)) {
        assert_eq!(*seed, price);
    }
}

/// The statements that bring `prices` and `models` up to `catalog`, in either order.
pub fn seed_statements(catalog: &PriceCatalog) -> [Statement; 2] {
    let prices: Vec<_> = catalog
        .models()
        .iter()
        .flat_map(|model| {
            model.prices.iter().map(|price| {
                let mut row = json!(price);
                row["model"] = json!(model.id());
                row
            })
        })
        .collect();
    let models: Vec<_> = catalog
        .models()
        .iter()
        .map(|model| {
            json!({
                "model": model.id(),
                "context_window_tokens": model.context_window_tokens,
                "long_prompt_above_tokens": model.long_prompt_above_tokens,
                "effective_from": model.effective_from,
            })
        })
        .collect();
    let rows_param = |rows: Vec<serde_json::Value>| {
        vec![Param::new(
            "rows",
            ParamValue::Text(serde_json::Value::Array(rows).to_string()),
        )]
    };
    [
        Statement::new(
            "INSERT INTO prices (model, bucket, service_tier, speed, region, prompt_tier, \
                effective_from, nano_usd_per_mtok, origin) \
             SELECT r.model, r.bucket, r.service_tier, r.speed, r.region, r.prompt_tier, \
                r.effective_from, r.nano_usd_per_mtok, 'seed' \
             FROM jsonb_to_recordset($1::jsonb) AS r(model text, bucket text, service_tier text, \
                speed text, region text, prompt_tier text, effective_from date, \
                nano_usd_per_mtok bigint) \
             WHERE r.nano_usd_per_mtok IS DISTINCT FROM ( \
                SELECT p.nano_usd_per_mtok FROM prices p WHERE p.origin = 'seed' AND p.tenant_id IS NULL \
                AND (p.model, p.bucket, p.service_tier, p.speed, p.region, p.prompt_tier, \
                     p.effective_from) \
                  = (r.model, r.bucket, r.service_tier, r.speed, r.region, r.prompt_tier, \
                     r.effective_from) \
                ORDER BY p.created_at DESC, p.price_id DESC LIMIT 1)",
            rows_param(prices),
        ),
        // A model with neither value adds a row only to clear values seeded before.
        Statement::new(
            "INSERT INTO models (model, context_window_tokens, long_prompt_above_tokens, \
                effective_from, origin) \
             SELECT r.model, r.context_window_tokens, r.long_prompt_above_tokens, \
                r.effective_from, 'seed' \
             FROM jsonb_to_recordset($1::jsonb) AS r(model text, context_window_tokens bigint, \
                long_prompt_above_tokens bigint, effective_from date) \
             WHERE NOT EXISTS (SELECT 1 FROM ( \
                SELECT m.context_window_tokens, m.long_prompt_above_tokens FROM models m \
                WHERE m.origin = 'seed' AND m.tenant_id IS NULL AND m.model = r.model \
                AND m.effective_from = r.effective_from ORDER BY m.created_at DESC, m.model_id DESC LIMIT 1) latest \
                WHERE (latest.context_window_tokens, latest.long_prompt_above_tokens) \
                    IS NOT DISTINCT FROM (r.context_window_tokens, r.long_prompt_above_tokens)) \
             AND (r.context_window_tokens IS NOT NULL OR r.long_prompt_above_tokens IS NOT NULL \
                OR EXISTS (SELECT 1 FROM models m WHERE m.origin = 'seed' AND m.tenant_id IS NULL \
                AND m.model = r.model))",
            rows_param(models),
        ),
    ]
}

/// The statement that replaces `model_rules` with `catalog`'s match rules, which
/// `llm_usage_lines` tries in their order.
pub fn model_rule_statement(catalog: &PriceCatalog) -> Statement {
    // Each rule's position is its place across every model's rules, in catalog order, which
    // `llm_usage_lines` tries first to last.
    let rules: Vec<_> = catalog
        .models()
        .iter()
        .flat_map(|model| model.rules().iter().map(move |rule| (model.id(), rule)))
        .zip(1..)
        .map(|((model, rule), position): ((&str, _), i32)| {
            json!({
                "position": position,
                "model": model,
                "kind": rule.kind(),
                "pattern": rule.pattern(),
            })
        })
        .collect();
    // One statement, so a reader never sees the rules half replaced: the upsert writes every
    // position, and the delete, reading the rows from before the statement, drops the rest.
    Statement::new(
        "WITH upserted AS ( \
                INSERT INTO model_rules (position, model, kind, pattern) \
                SELECT r.position, r.model, r.kind, r.pattern \
                FROM jsonb_to_recordset($1::jsonb) AS r(position integer, model text, kind text, \
                    pattern text) \
                ON CONFLICT (position) DO UPDATE \
                SET model = excluded.model, kind = excluded.kind, pattern = excluded.pattern \
                RETURNING position) \
             DELETE FROM model_rules WHERE position NOT IN (SELECT position FROM upserted)",
        vec![Param::new(
            "rows",
            ParamValue::Text(serde_json::Value::Array(rules).to_string()),
        )],
    )
}
