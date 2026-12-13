//! Junco, in two encodings of `formerly within 1h`.
//!
//! - [`Encoding::Last`]: Junco's native `last 1h` window. Records carry the implicit
//!   `_timestamp` field (set here from the generated timestamp, as Junco's own window tests do);
//!   a rule's tail sees only the events with `_timestamp + 3600 >= now`, where `now` is the
//!   candidate's `_timestamp`.
//! - [`Encoding::Cutoff`]: the earlier encoding, from before Junco had windows. Junco variables
//!   correlate the same field only, so the candidate's timestamp slot carries the cutoff
//!   `ts - 3600`, bound as `start`, and the tail requires `timestamp >= start`; the recorded
//!   event keeps its actual timestamp.
//!
//! Both drive `CompiledPolicy` and `History` directly, recording every event (Junco's
//! `RulePolicy` appends only grants and stamps `_timestamp` from the wall clock, so it cannot
//! replay generated timestamps). Nothing expires in this workload, so `RulePolicy`'s eviction of
//! events older than every window would evict nothing.

use std::sync::Arc;

use dogwood_performance::workload::GenEvent;
use history_semantics::PolicyDecision;
use history_semantics::policy::{CompiledPolicy, PolicyRule};
use history_store::{History, Store};
use history_syntax::{Record, Rule, TIMESTAMP, Value};
use junco_policy::{Junco, JuncoParser};

use crate::{Observer, Order, WINDOW};

/// How the one-hour window is expressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// Native `last 1h` windows.
    Last,
    /// `timestamp >= start`, with the candidate's timestamp slot holding the cutoff.
    Cutoff,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Last => "junco-last",
            Self::Cutoff => "junco-cutoff",
        }
    }
}

/// Fields for [`Encoding::Last`]; the timestamp is the implicit `_timestamp`.
#[derive(Clone, Debug, Junco)]
struct Windowed {
    action: String,
    user: String,
    server: String,
    session: String,
}

/// Fields for [`Encoding::Cutoff`].
#[derive(Clone, Debug, Junco)]
struct Timestamped {
    action: String,
    user: String,
    server: String,
    session: String,
    timestamp: i64,
}

/// The Dogwood policy set: Login's stand-in default deny, then `r0..r{count-1}` in `order`.
pub fn rules(encoding: Encoding, count: usize, pinned: bool, order: Order) -> Vec<Rule> {
    rules_for(encoding, order.indices(count), pinned)
}

/// Login's stand-in default deny, then the rules `r{i}` for `i` in `indices`, in that order.
pub fn rules_for(encoding: Encoding, indices: Vec<usize>, pinned: bool) -> Vec<Rule> {
    let scope = if pinned { "scope" } else { "_" };
    let session = if pinned { " && session == scope" } else { "" };
    let mut source = String::new();
    match encoding {
        Encoding::Last => {
            source.push_str("forbid (\"Login\", _, _, _) => any\n");
            for &index in &indices {
                source.push_str(&format!(
                    "forbid (\"Read\", _, target, {scope}) last 1h => any, [action == \"Login\" \
                     && server == target && user == \"blocked{index}\"{session}], any\n"
                ));
            }
        }
        Encoding::Cutoff => {
            source.push_str("forbid (\"Login\", _, _, _, _) => any\n");
            for &index in &indices {
                source.push_str(&format!(
                    "forbid (\"Read\", _, target, {scope}, start) => any, [action == \"Login\" \
                     && server == target && user == \"blocked{index}\"{session} \
                     && timestamp >= start], any\n"
                ));
            }
        }
    }
    let rules = match encoding {
        Encoding::Last => JuncoParser::from_str::<Windowed>(&source),
        Encoding::Cutoff => JuncoParser::from_str::<Timestamped>(&source),
    }
    .expect("Dogwood-equivalent policy parses");
    let window = u32::try_from(WINDOW).expect("window fits u32");
    for (index, rule) in rules.iter().enumerate() {
        let expected = (encoding == Encoding::Last && index > 0).then_some(window);
        assert_eq!(rule.last, expected, "rule {index} window");
    }
    rules
}

/// An event as Junco records it, and the candidate it decides.
#[derive(Clone, Debug)]
pub struct Prepared {
    record: Record,
    probe: Record,
}

impl Prepared {
    pub fn new(encoding: Encoding, event: &GenEvent) -> Self {
        let (action, user, server, session) = (
            event.action.to_owned(),
            event.user.clone(),
            event.server.clone(),
            event.session.clone(),
        );
        match encoding {
            Encoding::Last => {
                let fields = Windowed {
                    action,
                    user,
                    server,
                    session,
                }
                .into_record();
                let record = Record::new(
                    fields
                        .fields()
                        .iter()
                        .cloned()
                        .chain([(TIMESTAMP.to_owned(), Value::int(event.ts))]),
                );
                Self {
                    probe: record.clone(),
                    record,
                }
            }
            Encoding::Cutoff => {
                let record = Timestamped {
                    action,
                    user,
                    server,
                    session,
                    timestamp: event.ts,
                };
                let probe = Timestamped {
                    timestamp: event.ts - WINDOW,
                    ..record.clone()
                };
                Self {
                    record: record.into_record(),
                    probe: probe.into_record(),
                }
            }
        }
    }
}

/// A compiled policy and in-memory history.
pub struct Engine {
    encoding: Encoding,
    policy: CompiledPolicy<()>,
    history: History,
}

impl Engine {
    /// The combined layout: one compiled policy holding every rule, over one history.
    pub fn new(encoding: Encoding, count: usize, pinned: bool, order: Order) -> Self {
        Self::with_rules(encoding, order.indices(count), pinned)
    }

    /// One instance of the separate layout: only rule `r{index}` (and the Login rule), over its
    /// own store and history.
    pub fn single(encoding: Encoding, index: usize, pinned: bool) -> Self {
        Self::with_rules(encoding, vec![index], pinned)
    }

    fn with_rules(encoding: Encoding, indices: Vec<usize>, pinned: bool) -> Self {
        let fields = match encoding {
            Encoding::Last => Windowed::FIELDS,
            Encoding::Cutoff => Timestamped::FIELDS,
        };
        let store = Arc::new(Store::new(fields).expect("store"));
        let rules = rules_for(encoding, indices, pinned)
            .into_iter()
            .map(|rule| PolicyRule {
                rule,
                diagnostic: Box::new(|_| ("forbidden request".into(), Vec::new())),
            })
            .collect();
        Self {
            encoding,
            policy: CompiledPolicy::new(Arc::clone(&store), rules)
                .expect("Dogwood-equivalent policy compiles"),
            history: History::new(store).expect("history"),
        }
    }

    /// Record `event`, then decide it; `true` is allow.
    pub fn observe(&mut self, event: &GenEvent) -> bool {
        self.observe_prepared(&Prepared::new(self.encoding, event))
    }

    /// The timed step: append the record to the history, then decide the candidate. `push` takes
    /// the record by value, so every observation clones the prebuilt record: a real cost of the
    /// API, paid once per instance.
    pub fn observe_prepared(&mut self, event: &Prepared) -> bool {
        self.history
            .push(event.record.clone())
            .expect("record request");
        matches!(
            self.policy
                .decide(&self.history, &event.probe, || ())
                .expect("evaluate request"),
            PolicyDecision::Grant
        )
    }
}

impl Observer for Engine {
    type Input = Prepared;

    fn observe_prepared(&mut self, input: &Prepared) -> bool {
        Engine::observe_prepared(self, input)
    }
}
