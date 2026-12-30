//! The decisions of a scan's pass, apart from the stores: which blocks it plans, how a read over
//! the budget halves, what a plan shrinks to after its read, and how many blocks the next read
//! takes, a count [`PassBlocks`] keeps between reads. The pass ([`super::read_pass`]) and a
//! replay's range reads act on them against the stores.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use scry_store::BlockRange;

/// The last block of the next plan of a cursor with every block up to `done_hi` done, over a
/// table whose newest block is `block_max`: `blocks` past `done_hi`, or the table's newest when
/// the backlog is shorter. `None` when the table holds nothing past `done_hi`.
pub(super) fn planned_hi(done_hi: u64, block_max: Option<u64>, blocks: NonZeroU64) -> Option<u64> {
    let max = block_max.filter(|&max| max > done_hi)?;
    Some(max.min(done_hi.saturating_add(blocks.get())))
}

/// The last block of `range`'s first half, the longer one of an odd range: below `range`'s last
/// block for a range of two or more blocks, and that block for a single one.
pub(super) const fn first_half_last(range: BlockRange) -> u64 {
    range.lo() + (range.hi() - range.lo()) / 2
}

/// The last block a plan of `planned` shrinks to once a read of `read`, its first part, fitted
/// the budget; `None` when the read took the whole plan, which then stays as it is.
pub(super) fn shrunk_hi(planned: BlockRange, read: BlockRange) -> Option<u64> {
    (read != planned).then_some(read.hi())
}

/// How many blocks the next read of a range takes, as a scan's next pass or a replay's next read
/// of a block range: the most allowed at first, halved with each read over the read budget, and
/// doubled after a read of under a quarter of it, never past the most allowed, unless it only
/// shrinks. Its owner reads one range at a time, so the count only needs to live behind `&self`.
#[derive(Debug)]
pub(crate) struct PassBlocks {
    count: AtomicU64,
    max: NonZeroU64,
    can_grow: bool,
}

impl PassBlocks {
    /// A count that starts at `max`, the most a read may take.
    pub(crate) const fn new(max: NonZeroU64) -> Self {
        Self {
            count: AtomicU64::new(max.get()),
            max,
            can_grow: true,
        }
    }

    /// A count that starts at `max` and never grows, for reads whose streamed bytes don't
    /// measure what they read, such as a filtered read, which streams only the rows it keeps.
    pub(crate) const fn new_shrinking(max: NonZeroU64) -> Self {
        Self {
            can_grow: false,
            ..Self::new(max)
        }
    }

    /// The blocks the next read takes, never more than the count's max.
    pub(crate) fn count(&self) -> NonZeroU64 {
        let count = NonZeroU64::new(self.count.load(Ordering::Relaxed))
            .expect("the count starts at a non-zero max and every store is at least 1");
        // Halving the rerun of a saved plan longer than the max can store more than the max.
        count.min(self.max)
    }

    /// Sets the count to the blocks of the first half of `range`, whose read passed the budget,
    /// the half up to [`first_half_last`].
    pub(super) fn halve(&self, range: BlockRange) {
        self.count
            .store(first_half_last(range) - range.lo() + 1, Ordering::Relaxed);
    }

    /// Doubles a count that can grow, up to its max, after a read that streamed `streamed_bytes`,
    /// when that is under a quarter of its budget, `budget_bytes`.
    pub(super) fn grow_after(&self, streamed_bytes: usize, budget_bytes: usize) {
        if self.can_grow && streamed_bytes < budget_bytes / 4 {
            let doubled = self.count().get().saturating_mul(2).min(self.max.get());
            self.count.store(doubled, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::convert::Infallible;

    use proptest::prelude::*;
    use scry_store::{RAW_READ_BUDGET_BYTES, RawRead};

    use super::*;
    use crate::scan::read_fitting;

    fn range(lo: u64, hi: u64) -> BlockRange {
        BlockRange::new(lo, hi).expect("non-empty")
    }

    #[test]
    fn a_backlog_is_planned_in_capped_ranges_without_gaps_or_overlaps() {
        let blocks = NonZeroU64::new(1000).expect("not zero");
        let mut done_hi = 0;
        let mut ranges = Vec::new();
        while let Some(hi) = planned_hi(done_hi, Some(2500), blocks) {
            ranges.push((done_hi + 1, hi));
            done_hi = hi;
        }
        assert_eq!(ranges, [(1, 1000), (1001, 2000), (2001, 2500)]);
        assert_eq!(
            planned_hi(u64::MAX - 1, Some(u64::MAX), blocks),
            Some(u64::MAX)
        );
        assert_eq!(planned_hi(0, None, blocks), None, "an empty table");
    }

    #[test]
    fn a_pass_size_halves_past_the_budget_and_doubles_after_a_small_read_up_to_its_max() {
        let blocks = PassBlocks::new(NonZeroU64::new(8).expect("not zero"));
        let count = || blocks.count().get();
        assert_eq!(count(), 8, "starts at the max");

        // A read over the budget ends at the first half of its range, which later passes plan.
        assert_eq!(first_half_last(range(11, 18)), 14);
        blocks.halve(range(11, 18));
        assert_eq!(count(), 4);
        assert_eq!(
            first_half_last(range(11, 13)),
            12,
            "the longer half of an odd range"
        );
        blocks.halve(range(11, 13));
        assert_eq!(count(), 2);
        assert_eq!(first_half_last(range(11, 12)), 11);
        blocks.halve(range(11, 12));
        assert_eq!(count(), 1);
        assert_eq!(first_half_last(range(11, 11)), 11, "a single block");

        // A read of a quarter of the budget or more keeps the count; a smaller one doubles it,
        // never past the max.
        blocks.grow_after(RAW_READ_BUDGET_BYTES / 4, RAW_READ_BUDGET_BYTES);
        assert_eq!(count(), 1);
        for doubled in [2, 4, 8, 8] {
            blocks.grow_after(RAW_READ_BUDGET_BYTES / 4 - 1, RAW_READ_BUDGET_BYTES);
            assert_eq!(count(), doubled);
        }
        blocks.halve(range(1, 64));
        assert_eq!(count(), 8, "the max caps a halved range longer than it");
    }

    #[test]
    fn a_shrinking_pass_size_halves_past_the_budget_and_never_grows() {
        let blocks = PassBlocks::new_shrinking(NonZeroU64::new(8).expect("not zero"));
        blocks.halve(range(1, 8));
        blocks.grow_after(0, RAW_READ_BUDGET_BYTES);
        assert_eq!(blocks.count().get(), 4);
    }

    #[test]
    fn a_plan_shrinks_to_its_read_only_when_the_read_took_a_first_part_of_it() {
        assert_eq!(shrunk_hi(range(11, 18), range(11, 18)), None);
        assert_eq!(shrunk_hi(range(11, 18), range(11, 14)), Some(14));
        assert_eq!(shrunk_hi(range(11, 18), range(11, 11)), Some(11));
        assert_eq!(shrunk_hi(range(11, 11), range(11, 11)), None);
    }

    /// Where a model pass stops: one of the points a pass can fail at, or not at all.
    #[derive(Clone, Copy, Debug)]
    enum Stop {
        /// After it saved its plan, before it read.
        AfterPlan,
        /// After its read fitted, before it shrank its plan to the part read.
        AfterRead,
        /// After its inserts landed, before it marked the plan done.
        AfterInsert,
        /// It finished.
        Never,
    }

    /// One step of a model run: new blocks of these sizes land, then a pass runs and stops.
    #[derive(Clone, Debug)]
    struct Step {
        /// The new blocks' sizes, in bytes.
        landed: Vec<usize>,
        stop: Stop,
    }

    fn step() -> impl Strategy<Value = Step> {
        // Blocks from tiny to more than the whole budget, so reads halve down to one block.
        let size = prop_oneof![
            4 => 0..RAW_READ_BUDGET_BYTES / 64,
            1 => RAW_READ_BUDGET_BYTES / 4..RAW_READ_BUDGET_BYTES * 2,
        ];
        let stop = prop_oneof![
            Just(Stop::AfterPlan),
            Just(Stop::AfterRead),
            Just(Stop::AfterInsert),
            Just(Stop::Never),
            Just(Stop::Never),
        ];
        (proptest::collection::vec(size, 0..12), stop)
            .prop_map(|(landed, stop)| Step { landed, stop })
    }

    /// A cursor as the store keeps it: `done_hi` and a saved plan's last block.
    #[derive(Default)]
    struct StoredCursor {
        done_hi: u64,
        plan_hi: Option<u64>,
    }

    /// The model: a raw table, a cursor, and the ranges whose inserts landed and that finished.
    struct Model {
        /// One case's runtime, which every pass's read runs on.
        runtime: tokio::runtime::Runtime,
        /// Each block's size; block `n` is at index `n - 1`.
        sizes: Vec<usize>,
        cursor: StoredCursor,
        blocks: PassBlocks,
        /// Each range an insert landed under, as its tokens name it.
        inserted: BTreeSet<(u64, u64)>,
        finished: Vec<(u64, u64)>,
    }

    impl Model {
        /// Runs one pass in the order the pass performs its store calls, stopping at `stop`.
        fn pass(&mut self, stop: Stop) {
            // Lock: rerun a saved plan, else plan the next range.
            let block_max = u64::try_from(self.sizes.len()).ok().filter(|&max| max > 0);
            let planned_last = if let Some(plan_hi) = self.cursor.plan_hi {
                plan_hi
            } else {
                let Some(hi) = planned_hi(self.cursor.done_hi, block_max, self.blocks.count())
                else {
                    return;
                };
                self.cursor.plan_hi = Some(hi);
                hi
            };
            let planned = range(self.cursor.done_hi + 1, planned_last);
            if matches!(stop, Stop::AfterPlan) {
                return;
            }

            // Read within the budget; a single block is read whole whatever its size.
            let sizes = &self.sizes;
            let read = self
                .runtime
                .block_on(read_fitting(
                    planned,
                    &self.blocks,
                    RAW_READ_BUDGET_BYTES,
                    |read, budget_bytes| async move {
                        let bytes: usize = (read.lo()..=read.hi())
                            .map(|block| sizes[usize::try_from(block - 1).expect("small")])
                            .sum();
                        let fits = bytes <= budget_bytes || read.lo() == read.hi();
                        Ok::<_, Infallible>(fits.then(|| RawRead {
                            records: Vec::<()>::new(),
                            streamed_bytes: bytes,
                        }))
                    },
                ))
                .unwrap_or_else(|never| match never {});
            assert_eq!(read.range.lo(), planned.lo(), "a read starts at its plan");
            assert!(
                read.range.hi() <= planned.hi(),
                "a read stays within its plan"
            );
            if matches!(stop, Stop::AfterRead) {
                return;
            }

            // Shrink, insert, finish: finishing moves the cursor to the saved plan's last block.
            if let Some(hi) = shrunk_hi(planned, read.range) {
                assert!(
                    !self.inserted.contains(&(planned.lo(), planned.hi())),
                    "a plan whose inserts landed shrank to {hi}"
                );
                self.cursor.plan_hi = Some(hi);
            }
            self.inserted.insert((read.range.lo(), read.range.hi()));
            if matches!(stop, Stop::AfterInsert) {
                return;
            }
            let plan = range(
                self.cursor.done_hi + 1,
                self.cursor.plan_hi.take().expect("the pass saved its plan"),
            );
            self.cursor.done_hi = plan.hi();
            self.finished.push((plan.lo(), plan.hi()));
        }
    }

    proptest! {
        /// Whatever lands and wherever passes stop, the finished ranges cover every block up to
        /// the cursor once, in order; every range an insert landed under is finished or is the
        /// saved plan, so no rerun inserts under other tokens; and passes that finish catch up.
        #[test]
        fn passes_cover_each_block_once_and_rerun_their_saved_plan_whatever_stops_them(
            steps in proptest::collection::vec(step(), 1..40),
            max in 1_u64..16,
        ) {
            let mut model = Model {
                runtime: tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("a runtime"),
                sizes: Vec::new(),
                cursor: StoredCursor::default(),
                blocks: PassBlocks::new(NonZeroU64::new(max).expect("not zero")),
                inserted: BTreeSet::new(),
                finished: Vec::new(),
            };
            for Step { landed, stop } in steps {
                model.sizes.extend(landed);
                model.pass(stop);

                let mut next = 1;
                for &(lo, hi) in &model.finished {
                    prop_assert_eq!(lo, next, "finished ranges leave no gap and no overlap");
                    next = hi + 1;
                }
                prop_assert_eq!(next - 1, model.cursor.done_hi);
                let plan = model.cursor.plan_hi.map(|hi| (model.cursor.done_hi + 1, hi));
                for landed in &model.inserted {
                    prop_assert!(
                        model.finished.contains(landed) || plan == Some(*landed),
                        "inserts under {:?} belong to no finished range or saved plan",
                        landed
                    );
                }
            }

            // With nothing new landing, finished passes reach the table's newest block.
            for _ in 0..model.sizes.len() * 2 + 2 {
                model.pass(Stop::Never);
            }
            prop_assert_eq!(model.cursor.done_hi, u64::try_from(model.sizes.len()).expect("small"));
        }
    }
}
