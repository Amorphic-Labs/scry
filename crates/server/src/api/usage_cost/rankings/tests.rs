use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use proptest::prelude::*;
use scry_count::{
    CallKey, CallLine, CallList, CatalogPrice, ClassId, Held, LineOrigin, ModelCallLine, PriceBook,
    PriceEntry, PriceKind, PriceRow, PriceSpeed, PromptTier, TokenBucket, Tokens, count, epoch_day,
};
use scry_schema::{EventId, LlmCallId, UsageSource};
use scry_store::server::counter::{CallClass, Project, Projects};

use super::*;

const KINDS: [&str; 4] = ["included", "overflow", "metered", "unknown"];

/// The last has no price.
const MODELS: [&str; 3] = ["one-model", "another-model", "unpriced-model"];

/// One request of a session, perhaps left only in the session's fork.
#[derive(Clone, Copy, Debug)]
struct Call {
    holder: u8,
    second: u16,
    output: u32,
    /// One of [`MODELS`].
    model: &'static str,
    has_original: bool,
    kind: usize,
}

#[derive(Debug, Default)]
struct History {
    calls: Vec<Call>,
    /// The holders below session 1.
    children: BTreeSet<u8>,
    /// Holder, second and branch.
    moves: Vec<(u8, u16, u8)>,
    /// Repository, branch and second.
    links: Vec<(u8, u8, u16)>,
}

/// The first second of a quarter hour.
fn at(second: u16) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + i64::from(second), 0).expect("time")
}

fn nanos(second: u16) -> i64 {
    at(second).timestamp_nanos_opt().expect("time")
}

fn id(n: u8) -> SessionId {
    SessionId::from_bytes([n; 16])
}

fn ranking(basis: SpendBasis, range: std::ops::Range<u16>, limit: usize) -> Ranking {
    Ranking {
        filters: UsageTotalParams::default(),
        range: TimeRange::new(at(range.start), at(range.end)).expect("range"),
        basis,
        limit,
        token: PageToken {
            offset: 0,
            query_hash: 9,
            table: Some(71),
        },
    }
}

fn prices() -> PriceBook {
    // A token costs a millionth of a nano-dollar. Rounding first makes every
    // price here zero and sorts solely by id.
    PriceBook::from_rules([]).with([MODELS[0], MODELS[1]].map(|model| PriceEntry {
        kind: PriceKind::Change,
        model: model.into(),
        row: PriceRow::Rate(CatalogPrice {
            bucket: TokenBucket::Output,
            speed: PriceSpeed::Standard,
            service_tier: "".into(),
            region: "".into(),
            prompt_tier: PromptTier::Base,
            effective_from: epoch_day(),
            nano_usd_per_mtok: 1,
        }),
    }))
}

/// Each billing kind's class.
fn classes() -> BTreeMap<ClassId, CallClass> {
    (1..)
        .zip(KINDS)
        .map(|(n, kind)| {
            (
                ClassId(n),
                CallClass {
                    account: String::new(),
                    account_kind: String::new(),
                    person_id: String::new(),
                    billing_kind: kind.to_owned(),
                    started_by: String::new(),
                    call_model: None,
                    speed: None,
                    service_tier: None,
                },
            )
        })
        .collect()
}

impl History {
    fn root(&self, session: u8) -> u8 {
        if self.children.contains(&(session % 10)) {
            1
        } else {
            session
        }
    }

    fn repository(session: u8) -> String {
        format!("repo-{}", session % 10 % 2)
    }

    fn moves(&self, session: u8) -> Vec<(i64, String)> {
        let mut moves: Vec<_> = self
            .moves
            .iter()
            .filter(|(holder, ..)| *holder == session % 10)
            .map(|&(_, second, branch)| (nanos(second), format!("branch-{branch}")))
            .collect();
        moves.sort();
        moves
    }

    fn project(&self, session: u8) -> Project {
        Project {
            session_id: id(session),
            root: id(self.root(session)),
            repository: Some(Self::repository(session)),
            branch: Some("initial".into()),
            moves: self.moves(session),
        }
    }

    fn counted(&self) -> Counted {
        let mut projects = Projects::default();
        for (n, &(repository, branch, second)) in self.links.iter().enumerate() {
            let request = PullRequest {
                url: format!("url-{n:02}"),
                number: n as u64,
                title: None,
            };
            projects.link(
                &format!("repo-{repository}"),
                &format!("branch-{branch}"),
                nanos(second),
                request,
            );
        }
        let mut lists = BTreeMap::new();
        let mut facts = HashMap::new();
        for (n, call) in self.calls.iter().enumerate() {
            let key = (n as u128 + 1).to_be_bytes();
            facts.insert(
                EventId::from_bytes(key),
                ClassId(u32::try_from(call.kind + 1).expect("four kinds")),
            );
            let fork = LineOrigin::Copied {
                from: Some(id(call.holder)),
                has_new_time: false,
            };
            for (session, origin) in [(call.holder + 10, fork), (call.holder, LineOrigin::Own)] {
                if !call.has_original && session == call.holder {
                    continue;
                }
                let line = CallLine {
                    session: id(session),
                    at: at(call.second),
                    holds: Held::Model(ModelCallLine {
                        position: None,
                        id: CallKey::Request {
                            call: LlmCallId::from_bytes(key),
                            message: 1,
                        },
                        model: Some(call.model.parse().expect("model")),
                        tokens: Some(Tokens::from([0, 0, 0, 0, call.output, 0])),
                        reasoning: 0,
                        parts: Box::default(),
                        is_finished: true,
                        origin,
                        source: if call.holder % 2 == 0 {
                            UsageSource::Unlisted
                        } else {
                            UsageSource::Recorded
                        },
                        speed: None,
                        service_tier: None,
                        region: None,
                    }),
                };
                lists
                    .entry(id(session))
                    .or_insert_with(|| CallList::new(id(session)))
                    .join([line])
                    .expect("same holder");
                projects
                    .members
                    .insert(id(session), Arc::new(self.project(session)));
            }
        }
        // A child's calls can outlive or precede its root's.
        projects
            .members
            .entry(id(1))
            .or_insert_with(|| Arc::new(self.project(1)));
        Counted {
            number: 71,
            table: count(
                &lists
                    .into_values()
                    .map(|list| {
                        let mut list = Arc::new(list);
                        list.set_facts(&facts).expect("four classes");
                        list
                    })
                    .collect::<Vec<_>>(),
                &prices(),
            ),
            aborted: Arc::default(),
            classes: classes(),
            harnesses: Arc::default(),
            projects: Arc::new(projects),
        }
    }

    /// Each ranked list worked out one request at a time.
    fn expected(&self, list: List, range: &std::ops::Range<u16>) -> BTreeMap<String, Row> {
        let mut rows = BTreeMap::<String, Row>::new();
        for call in &self.calls {
            if !range.contains(&call.second) {
                continue;
            }
            let session = call.holder + if call.has_original { 0 } else { 10 };
            let root = self.root(session);
            let repository = Self::repository(root);
            let branch = self
                .moves(root)
                .into_iter()
                .rfind(|(time, _)| *time <= nanos(call.second))
                .map_or("initial".to_owned(), |(_, branch)| branch);
            let (key, member) = match list {
                List::Sessions => (id(session).to_string(), None),
                List::Trees => (id(root).to_string(), (session != root).then_some(session)),
                List::Work(WorkGroupBy::Repository) => (repository, Some(root)),
                List::Work(WorkGroupBy::Branch) => (format!("{repository} {branch}"), Some(root)),
                List::Work(WorkGroupBy::PullRequest) => {
                    let mut links: Vec<_> = self
                        .links
                        .iter()
                        .enumerate()
                        .filter(|(_, (repo, name, _))| {
                            format!("repo-{repo}") == repository
                                && format!("branch-{name}") == branch
                        })
                        .map(|(n, (.., second))| (*second, n))
                        .collect();
                    links.sort_unstable();
                    links.dedup_by(|later, kept| {
                        let same = later.0 == kept.0;
                        if same {
                            kept.1 = later.1;
                        }
                        same
                    });
                    let link = links
                        .iter()
                        .find(|(second, _)| *second >= call.second)
                        .or(links.last());
                    let key = link.map_or("~".to_owned(), |(_, n)| {
                        format!("{repository} {branch} url-{n:02}")
                    });
                    (key, Some(root))
                }
            };
            let row = rows.entry(key).or_default();
            row.members.extend(member);
            if call.model == MODELS[2] {
                row.unpriced += 1;
            } else {
                row.cost.add(KINDS[call.kind], Cost(call.output.into()));
            }
        }
        rows
    }
}

#[derive(Clone, Copy, Debug)]
enum List {
    Sessions,
    Trees,
    Work(WorkGroupBy),
}

#[derive(Debug, Default)]
struct Row {
    cost: ExactCost,
    unpriced: u64,
    /// The children of a tree, or the roots of a group of work.
    members: BTreeSet<u8>,
}

impl Ranking {
    /// Each row as its key, cost, unpriced lines and members.
    fn rows(
        &self,
        counted: &Counted,
        list: List,
    ) -> (Vec<(String, ExactCost, u64, u64)>, RankingPage) {
        if let List::Work(by) = list {
            let page = self.work(counted, by).expect("work");
            let key = |group| match group {
                WorkGroup::Repository { repository } => repository.expect("known"),
                WorkGroup::Branch { repository, branch } => {
                    format!("{} {}", repository.expect("known"), branch.expect("known"))
                }
                WorkGroup::PullRequest {
                    repository,
                    branch,
                    pull_request,
                } => format!("{repository} {branch} {}", pull_request.url),
                WorkGroup::NoPullRequest => "~".to_owned(),
            };
            let rows = page.items.into_iter().map(|row| {
                (
                    key(row.group),
                    row.cost_usd,
                    row.unpriced_line_count,
                    row.session_count,
                )
            });
            return (rows.collect(), page.page);
        }
        let page = self
            .sessions(counted, matches!(list, List::Trees))
            .expect("sessions");
        let rows = page.items.into_iter().map(|row| {
            let children = row.tree.map_or(0, |tree| tree.child_session_count);
            (
                row.session_id,
                row.cost_usd,
                row.unpriced_line_count,
                children,
            )
        });
        (rows.collect(), page.page)
    }
}

fn histories() -> impl Strategy<Value = History> {
    // Few enough instants that calls, moves, links and the range's ends often share one.
    let second = (0..40_u16).prop_map(|n| n * 100);
    let call = (
        1..6_u8,
        second.clone(),
        1..20_u32,
        prop::sample::select(MODELS.to_vec()),
        any::<bool>(),
        0..KINDS.len(),
    );
    (
        prop::collection::vec(call, 1..50),
        prop::collection::btree_set(2..6_u8, 0..4),
        prop::collection::vec((1..6_u8, second.clone(), 0..3_u8), 0..12),
        prop::collection::vec((0..2_u8, 0..3_u8, second), 0..12),
    )
        .prop_map(|(calls, children, moves, links)| History {
            calls: calls
                .into_iter()
                .map(|(holder, second, output, model, has_original, kind)| Call {
                    holder,
                    second,
                    output,
                    model,
                    has_original,
                    kind,
                })
                .collect(),
            children,
            moves,
            links,
        })
}

proptest! {
    #[test]
    fn every_page_and_its_omissions_add_up_to_the_surviving_requests(
        history in histories(),
        start in 0..20_u16,
        length in 1..20_u16,
        limit in 1..6_usize,
        basis in prop::sample::select(vec![SpendBasis::Total, SpendBasis::Spent, SpendBasis::PlanValue]),
    ) {
        let counted = history.counted();
        let range = start * 100..(start + length) * 100;
        for list in [
            List::Sessions,
            List::Trees,
            List::Work(WorkGroupBy::Repository),
            List::Work(WorkGroupBy::Branch),
            List::Work(WorkGroupBy::PullRequest),
        ] {
            let mut expected: Vec<_> = history
                .expected(list, &range)
                .into_iter()
                .map(|(key, row)| (key, row.cost, row.unpriced, row.members.len() as u64))
                .collect();
            expected.sort_by_key(|(_, cost, ..)| {
                let [plan, overflow, metered, unknown] =
                    [cost.included, cost.overflow, cost.metered, cost.unknown].map(|c| c.0);
                let spent = overflow + metered;
                std::cmp::Reverse(match basis {
                    SpendBasis::Total => [plan + spent + unknown, spent, plan],
                    SpendBasis::Spent => [spent, plan, unknown],
                    SpendBasis::PlanValue => [plan, spent, unknown],
                })
            });
            let mut total = ExactCost::default();
            for (_, cost, ..) in &expected {
                total.merge(*cost);
            }
            let mut query = ranking(basis, range.clone(), limit);
            let mut actual = Vec::new();
            loop {
                let (rows, page) = query.rows(&counted, list);
                let mut shown = page.omitted_usd;
                for (_, cost, ..) in &rows {
                    shown.merge(*cost);
                }
                prop_assert_eq!(page.total_usd, total);
                prop_assert_eq!(shown, total);
                actual.extend(rows);
                let Some(token) = page.next_page_token else { break };
                query.token = token.parse().expect("page");
                prop_assert_eq!(query.token.table, Some(71));
                prop_assert_eq!(query.token.offset, actual.len() as u64);
            }
            prop_assert_eq!(actual, expected, "{:?}", list);
        }
    }
}

#[test]
fn a_sub_nano_dollar_breaks_a_tie_and_an_orphan_keeps_the_estimate() {
    // The second holder has no known day. Its observation at 16 belongs, 17 does not.
    let calls = [(1, 3, 2, true), (2, 16, 3, false), (2, 17, 9, true)].map(
        |(holder, second, output, has_original)| Call {
            holder,
            second,
            output,
            model: MODELS[0],
            has_original,
            kind: 3,
        },
    );
    let history = History {
        calls: calls.into(),
        ..History::default()
    };
    let page = ranking(SpendBasis::Total, 3..17, 1)
        .sessions(&history.counted(), true)
        .expect("tree");
    assert_eq!(page.items[0].session_id, id(12).to_string());
    assert_eq!(
        page.items[0].cost_usd.unknown.to_string(),
        "0.000000000000003"
    );
    assert_eq!(page.items[0].cost_estimated_nano_usd.unknown, 0);
    assert_eq!(page.page.omitted_usd.unknown, Cost(2));
}

#[test]
fn a_tree_names_the_model_it_spent_the_most_on_rather_than_its_costliest_calls() {
    let calls = [(1, 5, 0, 2), (2, 5, 0, 2), (2, 7, 1, 2), (1, 9, 1, 0)].map(
        |(holder, output, model, kind)| Call {
            holder,
            second: 100,
            output,
            model: MODELS[model],
            has_original: true,
            kind,
        },
    );
    let history = History {
        calls: calls.into(),
        children: BTreeSet::from([2]),
        ..History::default()
    };
    // The plan paid for the largest call, so only the total puts its model first.
    for (basis, model) in [
        (SpendBasis::Spent, MODELS[0]),
        (SpendBasis::Total, MODELS[1]),
    ] {
        let page = ranking(basis, 0..900, 1)
            .sessions(&history.counted(), true)
            .expect("tree");
        assert_eq!(page.items[0].model, model);
    }
}
