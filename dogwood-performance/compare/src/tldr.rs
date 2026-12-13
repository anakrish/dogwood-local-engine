//! TL;DR (`tldr-policy`).
//!
//! Each rule `r{i}` is `Forbid`, with head `action == "Read"`, `server == $target` (and, pinned,
//! `session == $scope`), and tail `within(action == "Login" && user == "blocked{i}" &&
//! server == $target [&& session == $scope], 3600)`: a counter of at least one matching event
//! with `now - ts <= 3600` (inclusive), summarized per `(target[, scope])` key. Login's default
//! deny is `Forbid` with head `action == "Login"` and tail `Re::All`, which every history matches.
//!
//! TL;DR separates `decide` (pure) from `commit` (record). Its `check` commits only allowed
//! events, but Dogwood records every event, so one observed event is `decide` then `commit`,
//! both unconditional. Deciding before committing excludes the event itself from its own
//! decision; Dogwood records first, but here a Read's rules count only Logins, and every Login
//! is denied outright, so the event itself never changes its verdict.

use std::collections::BTreeMap;

use dogwood_performance::workload::GenEvent;
use tldr::{Caps, Cmp, Event, Mode, Policy, Re, Rule, Tail, Test, Value, Verdict, atom, val, var};

use crate::{Observer, Order, WINDOW};

/// Caps large enough that nothing in this workload is refused or evicted. The defaults allow
/// 64 rules; the workload loads up to 1,001. `bytes` (default 16 MiB) is raised so the byte
/// budget never refuses a load or commit; the differential reports what the policy actually
/// estimates. Every other cap keeps its default: keys (16,384 per rule) exceeds the 490
/// server/session keys the workload can create, a counter's `n` is 1, and the tails are shallow.
pub fn caps() -> Caps {
    Caps {
        rules: 1 << 11,
        bytes: 1 << 30,
        ..Caps::default()
    }
}

fn eq(field: &str, value: &str) -> Test {
    Test::Atom(atom(field, Cmp::Eq, val(value)))
}

fn bound(field: &str, name: &str) -> Test {
    Test::Atom(atom(field, Cmp::Eq, var(name)))
}

/// The Dogwood policy set: Login's default deny, then `r0..r{count-1}` in `order`.
pub fn rules(count: usize, pinned: bool, order: Order) -> Vec<Rule> {
    rules_for(order.indices(count), pinned)
}

/// Login's default deny, then the rules `r{i}` for `i` in `indices`, in that order.
pub fn rules_for(indices: Vec<usize>, pinned: bool) -> Vec<Rule> {
    let window = u64::try_from(WINDOW).expect("window fits u64");
    let mut rules = vec![Rule {
        mode: Mode::Forbid,
        head: vec![atom("action", Cmp::Eq, val("Login"))],
        tail: Tail::Re(Re::All),
    }];
    for index in indices {
        let mut head = vec![
            atom("action", Cmp::Eq, val("Read")),
            atom("server", Cmp::Eq, var("target")),
        ];
        let mut test = vec![
            eq("action", "Login"),
            eq("user", &format!("blocked{index}")),
            bound("server", "target"),
        ];
        if pinned {
            head.push(atom("session", Cmp::Eq, var("scope")));
            test.push(bound("session", "scope"));
        }
        rules.push(Rule {
            mode: Mode::Forbid,
            head,
            tail: Tail::within(Test::And(test), window),
        });
    }
    rules
}

/// `event` as a TL;DR event with sequence number `seq`.
pub fn prepare(event: &GenEvent, seq: u64) -> Event {
    let field = |name: &str, value: &str| (Value::from(name), Value::from(value));
    Event {
        ts: u64::try_from(event.ts).expect("non-negative timestamp"),
        seq,
        rec: Value::from(BTreeMap::from([
            field("action", event.action),
            field("user", &event.user),
            field("server", &event.server),
            field("session", &event.session),
        ])),
    }
}

/// A TL;DR policy with every rule loaded.
#[derive(Clone)]
pub struct Engine {
    policy: Policy,
    seq: u64,
}

impl Engine {
    /// The combined layout: one policy holding every rule.
    pub fn new(count: usize, pinned: bool, order: Order) -> Self {
        Self::with_rules(rules(count, pinned, order))
    }

    /// One instance of the separate layout: only rule `r{index}` (and the Login rule), with its
    /// own summaries.
    pub fn single(index: usize, pinned: bool) -> Self {
        Self::with_rules(rules_for(vec![index], pinned))
    }

    fn with_rules(rules: Vec<Rule>) -> Self {
        let mut policy = Policy::new(caps());
        for rule in rules {
            policy.rule(&rule).expect("Dogwood-equivalent rule loads");
        }
        Self { policy, seq: 0 }
    }

    /// Decide `event`, then commit it; `true` is allow.
    pub fn observe(&mut self, event: &GenEvent) -> bool {
        self.seq += 1;
        self.observe_prepared(&prepare(event, self.seq))
    }

    /// The timed step: decide the event, then commit it whatever the verdict. Refusals and
    /// uncertified verdicts are harness errors: the caps are meant never to refuse here.
    pub fn observe_prepared(&mut self, event: &Event) -> bool {
        let verdict = self.policy.decide(event).expect("decide in order");
        self.policy.commit(event).expect("commit fits the caps");
        match verdict {
            Verdict::Allow => true,
            Verdict::Deny(..) => false,
            Verdict::Uncertified(rule, why) => panic!("rule {rule} uncertified: {why:?}"),
        }
    }

    /// The policy's estimated bytes and summary cells.
    pub fn usage(&self) -> (usize, usize) {
        (self.policy.bytes(), self.policy.cells())
    }
}

impl Observer for Engine {
    type Input = Event;

    fn observe_prepared(&mut self, input: &Event) -> bool {
        Engine::observe_prepared(self, input)
    }
}
