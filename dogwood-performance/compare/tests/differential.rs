//! Untimed cross-engine differential check for the `engines` benchmark and `decide_latency`.
//!
//! Every event is observed, in the same order, by Dogwood's local engine (configured as
//! `decide_latency` configures it), Dogwood's reference engine, Junco in both window encodings, and
//! TL;DR, each in both layouts: combined (one instance holding every policy, in both rule orders)
//! and separate (one instance per policy, each recording every event; denied if any instance
//! denies). Every verdict must agree.
//!
//! Verdict mapping: `true` means allowed. Every generated event is a Dogwood `request` event, which
//! the event schemas declare a decision kind, so Dogwood must return `Some(response)` for Login as
//! well as Read; `None` is rejected as a harness error rather than mapped to deny. Responses
//! carrying evaluation errors are rejected, so a fail-closed deny cannot pass as a policy deny.
//! TL;DR's `Uncertified` verdicts and refused commits are likewise harness errors.

use dogwood_compare::dogwood::{self, Kind, Lowerer};
use dogwood_compare::junco::{self, Encoding};
use dogwood_compare::{
    Fleet, HISTORY, LOGIN_EVERY, Observer, Order, SERVERS, SESSIONS, WINDOW, allow_probe,
    deny_probe, history, tldr,
};
use dogwood_language::Response;
use dogwood_performance::workload::{GenEvent, Pinning, WINDOW_SECONDS, event_stream};

const COUNTS: [usize; 3] = [10, 100, 1000];
const PINNINGS: [Pinning; 2] = [Pinning::Unpinned, Pinning::PinnedSession];
const ORDERS: [Order; 2] = [Order::Dogwood, Order::R0Last];
const ENCODINGS: [Encoding; 2] = [Encoding::Last, Encoding::Cutoff];
/// The length of the generated stream `decide_latency`'s own cross-check uses.
const CHECK_EVENTS: usize = 456;
/// A second, untimed session count: 7 divides `SERVERS`, so every server match is also a session
/// match and the pinned rules deny generated Reads too (with 10 sessions they never do).
const ALIGNED_SESSIONS: usize = 7;

/// Every engine, observing in lockstep, in both layouts.
struct Engines {
    /// Dogwood local and reference, combined layout.
    dogwood: Vec<(String, dogwood::Engine)>,
    /// Dogwood local and reference, separate layout: one instance per policy.
    dogwood_separate: Vec<(String, Vec<dogwood::Engine>)>,
    junco: Vec<(String, Box<dyn Observer<Input = junco::Prepared>>, Encoding)>,
    /// TL;DR, combined layout.
    tldr: Vec<(String, tldr::Engine)>,
    /// TL;DR, separate layout.
    tldr_separate: Fleet<tldr::Engine>,
    seq: u64,
    label: String,
}

impl Engines {
    fn new(count: usize, pinning: Pinning) -> Self {
        let pinned = pinning == Pinning::PinnedSession;
        let lowerer = Lowerer::new(pinning);
        let mut dogwood = Vec::new();
        let mut dogwood_separate = Vec::new();
        for kind in [Kind::Local, Kind::Reference] {
            for order in ORDERS {
                dogwood.push((
                    format!("{} combined {order:?}", kind.label()),
                    dogwood::Engine::new(kind, lowerer.lower(order.indices(count))),
                ));
            }
            dogwood_separate.push((
                format!("{} separate", kind.label()),
                (0..count)
                    .map(|index| dogwood::Engine::single(kind, &lowerer, index))
                    .collect(),
            ));
        }
        let mut junco: Vec<(String, Box<dyn Observer<Input = _>>, _)> = Vec::new();
        let mut tldr = Vec::new();
        for encoding in ENCODINGS {
            for order in ORDERS {
                junco.push((
                    format!("{} combined {order:?}", encoding.label()),
                    Box::new(junco::Engine::new(encoding, count, pinned, order)),
                    encoding,
                ));
            }
            junco.push((
                format!("{} separate", encoding.label()),
                Box::new(Fleet(
                    (0..count)
                        .map(|index| junco::Engine::single(encoding, index, pinned))
                        .collect(),
                )),
                encoding,
            ));
        }
        for order in ORDERS {
            tldr.push((
                format!("tldr combined {order:?}"),
                tldr::Engine::new(count, pinned, order),
            ));
        }
        Self {
            dogwood,
            dogwood_separate,
            junco,
            tldr,
            tldr_separate: Fleet(
                (0..count)
                    .map(|index| tldr::Engine::single(index, pinned))
                    .collect(),
            ),
            seq: 0,
            label: format!("{}/{count}p", pinning.label()),
        }
    }

    /// Observe `event` in every engine and return the common verdict, panicking on any mismatch.
    fn observe(&mut self, event: &GenEvent, case: &str) -> bool {
        let label = self.label.clone();
        let rendered = dogwood::prepare(event);
        let mut verdicts = Vec::new();
        for (name, engine) in &mut self.dogwood {
            verdicts.push((
                name.clone(),
                verdict(engine.respond(&rendered), name, &label, case),
            ));
        }
        for (name, instances) in &mut self.dogwood_separate {
            // Every instance records the event; denied if any instance denies.
            let mut allowed = true;
            for (index, engine) in instances.iter_mut().enumerate() {
                allowed &= verdict(
                    engine.respond(&rendered),
                    &format!("{name} instance r{index}"),
                    &label,
                    case,
                );
            }
            verdicts.push((name.clone(), allowed));
        }
        for (name, engine, encoding) in &mut self.junco {
            let prepared = junco::Prepared::new(*encoding, event);
            verdicts.push((name.clone(), engine.observe_prepared(&prepared)));
        }
        self.seq += 1;
        let prepared = tldr::prepare(event, self.seq);
        for (name, engine) in &mut self.tldr {
            verdicts.push((name.clone(), engine.observe_prepared(&prepared)));
        }
        verdicts.push((
            "tldr separate".to_owned(),
            self.tldr_separate.observe_prepared(&prepared),
        ));
        let first = verdicts[0].1;
        assert!(
            verdicts.iter().all(|(_, allowed)| *allowed == first),
            "{label}: verdicts differ at {case} ({event:?}): {verdicts:?}"
        );
        first
    }

    /// TL;DR's estimated bytes and summary cells: the largest combined policy, and the separate
    /// layout's total.
    fn tldr_usage(&self) -> ((usize, usize), (usize, usize)) {
        let combined = self
            .tldr
            .iter()
            .map(|(_, engine)| engine.usage())
            .fold((0, 0), |(bytes, cells), (b, c)| {
                (bytes.max(b), cells.max(c))
            });
        let separate = self
            .tldr_separate
            .0
            .iter()
            .map(tldr::Engine::usage)
            .fold((0, 0), |(bytes, cells), (b, c)| (bytes + b, cells + c));
        (combined, separate)
    }
}

fn verdict(response: Option<Response>, engine: &str, label: &str, case: &str) -> bool {
    let response = response.unwrap_or_else(|| {
        panic!("{label}: Dogwood {engine} returned no decision at {case}; every event decides")
    });
    let errors: Vec<_> = response.diagnostics().errors().collect();
    assert!(
        errors.is_empty(),
        "{label}: Dogwood {engine} reported evaluation errors at {case}: {errors:?}"
    );
    response.allowed()
}

#[test]
fn window_matches_dogwood() {
    assert_eq!(WINDOW, i64::try_from(WINDOW_SECONDS).unwrap());
}

#[test]
fn generated_stream() {
    let mut cases = 0;
    for pinning in PINNINGS {
        for count in COUNTS {
            let (mut read_allows, mut read_denies) = (0, 0);
            for sessions in [SESSIONS, ALIGNED_SESSIONS] {
                let events = event_stream(CHECK_EVENTS, sessions, SERVERS, LOGIN_EVERY);
                let mut engines = Engines::new(count, pinning);
                let (mut allows, mut denies, mut stream_read_denies) = (0, 0, 0);
                for (index, event) in events.iter().enumerate() {
                    if engines.observe(event, &format!("{sessions}-session event {index}")) {
                        allows += 1;
                    } else {
                        denies += 1;
                        stream_read_denies += usize::from(event.decides);
                    }
                }
                cases += events.len();
                let ((bytes, cells), (separate_bytes, separate_cells)) = engines.tldr_usage();
                println!(
                    "generated {} with {sessions} sessions: {} events, {allows} allow, \
                     {denies} deny ({stream_read_denies} Read denies); TL;DR combined {bytes} \
                     bytes, {cells} cells; separate {separate_bytes} bytes, {separate_cells} cells",
                    engines.label,
                    events.len()
                );
                read_allows += allows;
                read_denies += stream_read_denies;
            }
            assert!(
                read_allows > 0 && read_denies > 0,
                "{}/{count}p: generated streams need both allowed and denied Reads",
                pinning.label()
            );
        }
    }
    println!("generated stream: {cases} events agreed in every engine");
}

/// `decide_latency`'s and `engines`' timed fixtures: preload 0..200, then observe 201 (allowed)
/// or the deny probe (denied).
#[test]
fn timed_fixture() {
    let history = history();
    let probe = allow_probe();
    assert_eq!(probe.ts, i64::try_from(HISTORY + 1).unwrap());
    assert!(probe.decides);
    let deny = deny_probe();
    for pinning in PINNINGS {
        for count in COUNTS {
            for (name, probe, expected) in [("allow", &probe, true), ("deny", &deny, false)] {
                let mut engines = Engines::new(count, pinning);
                for (index, event) in history.iter().enumerate() {
                    engines.observe(event, &format!("preload event {index}"));
                }
                let allowed = engines.observe(probe, &format!("timed {name} probe"));
                assert_eq!(allowed, expected, "{}: timed {name} probe", engines.label);
                let ((bytes, cells), (separate_bytes, separate_cells)) = engines.tldr_usage();
                println!(
                    "timed {name} probe {}: allowed={allowed}; TL;DR combined {bytes} bytes, \
                     {cells} cells; separate {separate_bytes} bytes, {separate_cells} cells",
                    engines.label
                );
            }
        }
    }
}

/// Cases the generated stream never reaches: a pinned session match, rules other than `r0`,
/// and both sides of the inclusive one-hour boundary.
#[test]
fn targeted_cases() {
    const LOGIN_AT: i64 = 10_000;
    let event = |action: &'static str, user: &str, server: &str, session: &str, ts| GenEvent {
        action,
        ts,
        user: user.into(),
        server: server.into(),
        session: session.into(),
        decides: action == "Read",
    };
    let mut total = 0;
    for pinning in PINNINGS {
        let pinned = pinning == Pinning::PinnedSession;
        for count in COUNTS {
            let last = format!("blocked{}", count - 1);
            let out_of_range = format!("blocked{count}");
            // (Login user, Read age, Read server, Read session, expected allow); Login is s0/sess0.
            let cases = [
                ("blocked0", 1, "s0", "sess0", false),
                ("blocked0", 1, "s0", "sess1", pinned),
                ("blocked0", 1, "s1", "sess0", true),
                ("blocked0", WINDOW, "s0", "sess0", false),
                ("blocked0", WINDOW + 1, "s0", "sess0", true),
                ("blocked0", WINDOW, "s0", "sess1", pinned),
                (last.as_str(), 1, "s0", "sess0", false),
                (last.as_str(), WINDOW, "s0", "sess1", pinned),
                (last.as_str(), WINDOW + 1, "s0", "sess0", true),
                (out_of_range.as_str(), 1, "s0", "sess0", true),
                ("u0", 1, "s0", "sess0", true),
            ];
            let (mut allows, mut denies) = (0, 0);
            for (user, age, server, session, expected) in cases {
                let case = format!(
                    "targeted Login by {user} on s0/sess0, Read {age}s later on {server}/{session}"
                );
                let mut engines = Engines::new(count, pinning);
                let login = event("Login", user, "s0", "sess0", LOGIN_AT);
                assert!(!engines.observe(&login, &format!("{case}: Login")));
                let read = event("Read", "u1", server, session, LOGIN_AT + age);
                let allowed = engines.observe(&read, &case);
                assert_eq!(
                    allowed, expected,
                    "{}: all engines agree but differ from the expected verdict at {case}",
                    engines.label
                );
                if allowed {
                    allows += 1;
                } else {
                    denies += 1;
                }
            }
            total += cases.len();
            println!(
                "targeted {}/{count}p: {} Reads, {allows} allow, {denies} deny",
                pinning.label(),
                cases.len()
            );
        }
    }
    println!("targeted: {total} Reads agreed in every engine");
}
