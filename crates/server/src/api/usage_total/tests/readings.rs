use scry_feature_usage_cost::{Attribution, Figure, Usage};
use scry_query::test_util::{metric_query, time_zone};

use super::*;

#[test]
fn a_daily_total_needs_both_readings_on_that_local_day() {
    let start = "2026-01-01T18:00:00Z"
        .parse::<DateTime<Utc>>()
        .expect("time");
    let session = SessionId::from_bytes([1; 16]);
    let mut list = CallList::new(session);
    let lines = [
        (0, UsageSource::Recorded, 10),
        (1, UsageSource::WorkedOut, 7),
        (2, UsageSource::Unexplained, 5),
    ]
    .map(|(i, source, tokens)| CallLine {
        session,
        at: start + TimeDelta::minutes(i64::from(i) * 15),
        holds: Held::Model(ModelCallLine {
            position: None,
            id: CallKey::RunningTotal {
                call: LlmCallId::from_bytes([i; 16]),
                offset: u64::from(i) + 1,
            },
            model: Some("claude-haiku-5-5".parse().expect("model")),
            tokens: Some(Tokens::from([tokens, 0, 0, 0, 0, 0])),
            reasoning: 0,
            parts: Box::default(),
            is_finished: true,
            origin: LineOrigin::Own,
            source,
            speed: None,
            service_tier: None,
            region: None,
        }),
    });
    list.join(lines).expect("one session");
    let mut counted = history(start);
    counted.table = scry_count::count(&[Arc::new(list)], PriceBook::built_in());
    let params = UsageTotalParams::parse(Vec::new(), &time_zones(&["UTC"])).expect("range");
    // The first reading precedes the requested range. Local midnight in
    // Kathmandu falls between it and the second reading.
    let range = TimeRange::new(
        start + TimeDelta::minutes(15),
        start + TimeDelta::minutes(45),
    )
    .expect("positive interval");
    let dates = ["2026-01-01", "2026-01-02", "2026-01-02"].map(str::to_owned);
    let (total, days, undated) = params.totals(&counted, range, &dates);
    assert_eq!(undated.expect("both balances").input_uncached, 12);
    assert_eq!(total.input_uncached, 12);
    assert_eq!(total.calls, 0);
    assert!(days.is_empty());
    let (same, days, undated) =
        params.totals(&counted, range, &["2026-01-01"; 3].map(str::to_owned));
    assert_eq!(undated.expect("unexplained balance").input_uncached, 5);
    assert_eq!(same, total);
    assert_eq!(days.len(), 1);
    assert_eq!(days[0].total.input_uncached, 7);

    let def = Figure::Tokens.def();
    for (zone, midnight, dated, balance) in [
        ("Asia/Kathmandu", "2026-01-01T18:15:00Z", 0.0, 12.0),
        ("UTC", "2026-01-01T00:00:00Z", 7.0, 5.0),
    ] {
        let mut query = metric_query(range, None, &[]);
        query.shape = QueryShape::Series {
            time_zone: time_zone(zone),
            bucket: "1d".parse().expect("day"),
        };
        query.group_by = Some(Box::new([]));
        let day = midnight.parse().expect("midnight");
        let usage = Usage::read(&counted.table, &query, vec![day], &[day], |_| {
            Attribution::default()
        });
        check_export(&usage, range, zone);
        let value = |query: &scry_query::MetricQuery| {
            let page = usage.answer(&def, query, None);
            let answer = crate::metrics::MetricResponse::new(&def, query, page, Some(1));
            serde_json::to_value(answer).expect("metric response")
        };
        let series = &value(&query)["series"][0];
        assert_eq!(series["points"][0]["values"][0], dated);
        assert_eq!(series["undated"]["values"][0], balance);
        query.shape = QueryShape::Totals;
        let total = &value(&query)["series"][0];
        assert_eq!(total["points"][0]["values"][0], 12.0);
        assert!(total.get("undated").is_none());
    }
}

fn check_export(usage: &Usage<'_>, range: TimeRange, zone: &str) {
    let figures = scry_feature_usage_cost::FiguresQuery {
        range,
        compared: None,
        time_zone: time_zone(zone),
        bucket: "1d".parse().expect("day"),
    };
    let answer = figures.answer(usage, None, None);
    let mut exported = BTreeMap::new();
    crate::api::usage_cost::add_days(&mut exported, &answer.figures);
    assert_eq!(
        exported
            .values()
            .map(|row| row.tokens.input_uncached)
            .sum::<u64>(),
        12,
        "the export must add up to the range even when no day owns the balance",
    );
    let unknown = exported
        .values()
        .find(|row| row.day.is_none())
        .expect("a balance");
    assert_eq!(unknown.day_label(&BTreeMap::new()), "undated");
    assert_eq!(
        unknown.tokens.input_uncached,
        if zone == "UTC" { 5 } else { 12 }
    );
}
