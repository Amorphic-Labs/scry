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
    let (total, days) = params.totals(&counted, range, &dates);
    assert_eq!(total.input_uncached, 12);
    assert_eq!(total.calls, 0);
    assert!(days.is_empty());
    let (same, days) = params.totals(&counted, range, &["2026-01-01"; 3].map(str::to_owned));
    assert_eq!(same, total);
    assert_eq!(days.len(), 1);
    assert_eq!(days[0].total.input_uncached, 7);
}
