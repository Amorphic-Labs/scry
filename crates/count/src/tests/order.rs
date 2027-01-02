use super::*;

#[test]
fn packing_an_offset_keeps_every_nanosecond() {
    let mut list = CallList::new(session(1));
    let times = [i64::MIN, -1, 0, 1_800_000_000_123_456_789, i64::MAX];
    list.join(times.into_iter().map(|nanos| CallLine {
        at: DateTime::from_timestamp_nanos(nanos),
        ..reply(2, u64::MAX, 7)
    }))
    .expect("one session");
    let mut actual = list
        .calls
        .iter()
        .map(|r| {
            let detail = list.detail(r);
            assert_eq!(
                r.position(detail),
                Some((EventId::from_bytes([2; 16]), u64::MAX))
            );
            r.at(detail)
        })
        .collect::<Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, times);
}

#[test]
fn source_offsets_fit_alongside_billing_classes_and_tools() {
    let mut list = Arc::new(CallList::new(session(1)));
    let mut facts = CallFacts::default();
    let lines = (0..1000).flat_map(|i| {
        let mut model = call(i);
        model.position = Some((EventId::from_bytes([1; 16]), u64::from(i) * 2_000));
        let id = model.id.event();
        facts.insert(id, ClassId(i % 4 + 1));
        let at = i64::from(i) * 5;
        [
            line(1, at, Held::Model(model)),
            line(
                1,
                at,
                Held::Tool {
                    id,
                    is_copied: false,
                },
            ),
        ]
    });
    Arc::make_mut(&mut list).join(lines).expect("one session");
    list.set_facts(&facts).expect("four classes");
    let bytes = lists_bytes(&[list]);
    assert!(bytes * 700 < 50_000_000, "{bytes} bytes per thousand");
}

fn reply(file: u8, offset: u64, output: u32) -> CallLine {
    let mut reply = call(1);
    reply.position = Some((EventId::from_bytes([file; 16]), offset));
    reply.tokens = Some(Tokens::from([1, 0, 0, 0, output, 0]));
    line(1, i64::from(output), Held::Model(reply))
}

#[test]
fn offsets_survive_a_join_and_reclassification_but_do_not_order_different_files() {
    let first = reply(1, 99, 140);
    let correction = reply(1, 1 << 32, 100);
    let other = reply(2, 11, 120);
    let mut list = Arc::new(CallList::new(session(1)));
    for batch in [
        vec![correction.clone()],
        vec![first.clone(), correction],
        vec![other, first],
    ] {
        Arc::make_mut(&mut list).join(batch).expect("one session");
    }
    let facts = CallFacts::from([(call(1).id.event(), ClassId(1))]);
    list.set_facts(&facts).expect("one class");
    let table = count(&[list], PriceBook::built_in());
    let calls = table.calls(session(1));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].sum.tokens[4], 120);
    assert_eq!(calls[0].cell.class, ClassId(1));
    let versions = table.disagreements(session(1));
    assert_eq!(versions.len(), 3);
    assert_eq!(versions.iter().filter(|v| v.selected).count(), 1);
}
