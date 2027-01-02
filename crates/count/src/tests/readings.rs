use super::*;
use proptest::prelude::RngExt as _;
use proptest::test_runner::{RngAlgorithm, TestRng};

fn reading(file: u8, offset: u64, input: u32) -> CallLine {
    line(
        1,
        i64::from(input),
        Held::Model(ModelCallLine {
            id: CallKey::RunningTotal {
                call: LlmCallId::from_bytes([42; 16]),
                offset,
            },
            position: Some((EventId::from_bytes([file; 16]), offset)),
            tokens: Some(Tokens::from([input, 0, 0, 0, 0, 0])),
            reasoning: 0,
            source: UsageSource::Unlisted,
            ..call(0)
        }),
    )
}

fn batch(lines: &[CallLine]) -> Arc<CallList> {
    let mut list = CallList::new(lines[0].session);
    list.join(lines.iter().cloned()).expect("one file");
    Arc::new(list)
}

#[test]
fn a_reply_and_its_summary_count_once_in_every_delivery_order() {
    let mut rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
    for seed in 0..2048 {
        // The model made one listed request and two unlisted helper requests.
        let listed = rng.random_range(1..1000);
        let first = rng.random_range(1..1000);
        let last = rng.random_range(1..1000);
        let mut spent = first + listed + last;
        let mut reply = call(seed);
        // Some summaries report only input. The reply still proves its output.
        let output = rng.random_range(0..100);
        reply.tokens = Some(Tokens::from([listed, 0, 0, 0, output, 0]));
        reply.position = Some((EventId::from_bytes([1; 16]), 10));
        reply.reasoning = 0;
        let at = rng.random_range(0..5000);
        let mut initial = vec![reading(1, 0, 0), reading(1, 20, first)];
        let mut closing = vec![reading(1, 40, spent)];
        let mut holder = 1;
        match seed % 8 {
            0 => {}
            // The only listed copy survives in the fork.
            1 => {
                holder = 2;
                reply.origin = copy(1);
            }
            // An ordinary subagent contributes to the same total.
            2 => holder = 2,
            // A second file holds the same snapshots at different offsets.
            3 => closing.extend([reading(2, 60, first), reading(2, 80, spent)]),
            // The listed request was already present when its retry arrived.
            4 => initial.push(line(1, at, Held::Model(reply.clone()))),
            // Resuming restores a nonzero balance at the start of the file.
            5 => {
                initial = vec![reading(1, 0, 100)];
                closing = vec![reading(1, 40, spent + 100)];
            }
            // Clearing history resets the counter without refunding past work.
            6 => {
                closing.extend([reading(1, 60, 0), reading(1, 80, last)]);
                spent += last;
            }
            _ => closing[0].at += chrono::TimeDelta::days(1),
        }
        let mut actual = vec![line(holder, at, Held::Model(reply))];
        if holder != 1 {
            actual.push(parent(holder, 1));
        }
        let pieces = [batch(&initial), batch(&closing), batch(&actual)];
        for [a, b, c] in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let delivery = [a, b, c, b].map(|i| Arc::clone(&pieces[i]));
            let counted = count(&delivery, PriceBook::built_in());
            let range = time(-1)..time(100_000);
            let total = counted.sum_by(range.clone(), |_| Some(()))[&()];
            assert_eq!(
                (total.calls, total.tokens[0], total.tokens[4]),
                (1, u64::from(spent), u64::from(output)),
                "seed {seed}, delivery {a} {b} {c}"
            );
            let days = counted.sum_by(range, |cell| Some(cell.day_in(&Utc)));
            if seed % 8 == 7 {
                assert!(days[&None].tokens[0] >= u64::from(last));
            }
            let mut combined = Sum::default();
            for sum in days.values() {
                combined += *sum;
            }
            assert_eq!(combined, total);
        }
    }
}
