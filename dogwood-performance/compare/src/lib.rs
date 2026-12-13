//! Dogwood `decide_latency`'s selective Login/Read workload expressed for Junco and TL;DR.
//!
//! Every engine consumes the same [`GenEvent`]s from Dogwood's generator and decides the same
//! policy: `N` forbids, where rule `r{i}` denies a Read when a Login by `blocked{i}` to the same
//! server (and, pinned, the same session) occurred in the closed window `[now - 3600, now]`, and
//! every Login is denied (Dogwood's default deny: its only permit names Read).
//!
//! Each engine is driven as Dogwood's `is_authorized` is: every event, allowed or denied, is
//! recorded, and its verdict is returned. [`Order`] chooses where `r0`, the only rule the
//! generated history can satisfy, sits: Junco and TL;DR stop at the first violated rule, whereas
//! Dogwood evaluates every forbid.

use dogwood_performance::workload::{GenEvent, event_stream};

pub mod dogwood;
pub mod junco;
pub mod tldr;

/// One engine instance driven event by event: record the prebuilt input in the instance's state
/// and decide it. `true` is allow. Converting a [`GenEvent`] to `Input` happens beforehand, once.
pub trait Observer {
    /// The engine's native event, prebuilt from a [`GenEvent`].
    type Input;

    /// Record `input` and decide it.
    fn observe_prepared(&mut self, input: &Self::Input) -> bool;
}

/// How `N` policies are deployed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// One instance whose policy set holds all `N` policies, with one shared state.
    Combined,
    /// `N` independent instances, each holding one policy and its own state; every event goes to
    /// every instance, and the event is denied if any instance denies it.
    Separate,
}

impl Layout {
    pub fn label(self) -> &'static str {
        match self {
            Self::Combined => "combined",
            Self::Separate => "separate",
        }
    }
}

/// The separate layout: independent instances that all observe every event.
pub struct Fleet<E>(pub Vec<E>);

impl<E: Observer> Observer for Fleet<E> {
    type Input = E::Input;

    /// Every instance records and decides `input`; no instance is skipped once another denies,
    /// since each must record the event anyway. Denied if any instance denies.
    fn observe_prepared(&mut self, input: &E::Input) -> bool {
        let mut allowed = true;
        for instance in &mut self.0 {
            allowed &= instance.observe_prepared(input);
        }
        allowed
    }
}

/// `decide_latency`'s preload: events `0..HISTORY` are recorded before the timed probe.
pub const HISTORY: usize = 200;
/// `decide_latency`'s sessions, servers, and Login cadence.
pub const SESSIONS: usize = 10;
pub const SERVERS: usize = 49;
pub const LOGIN_EVERY: usize = 5;
/// `formerly within 1h`, in the generated timestamps' seconds.
pub const WINDOW: i64 = 3600;

/// Rule order after the shared Login rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// Dogwood's order, `r0..r{N-1}`: a denial stops at `r0`.
    Dogwood,
    /// `r{N-1}..r0`: a denial evaluates every rule first, as Dogwood always does.
    R0Last,
}

impl Order {
    /// Rule indices in this order.
    pub fn indices(self, count: usize) -> Vec<usize> {
        match self {
            Self::Dogwood => (0..count).collect(),
            Self::R0Last => (0..count).rev().collect(),
        }
    }
}

/// `decide_latency`'s warm-up history: events `0..HISTORY`.
pub fn history() -> Vec<GenEvent> {
    event_stream(HISTORY, SESSIONS, SERVERS, LOGIN_EVERY)
}

/// `decide_latency`'s allowing probe: the first decision after the history (event 201; event 200
/// is a Login and is not recorded).
pub fn allow_probe() -> GenEvent {
    event_stream(HISTORY + LOGIN_EVERY, SESSIONS, SERVERS, LOGIN_EVERY)
        .into_iter()
        .skip(HISTORY)
        .find(|event| event.decides)
        .expect("a decision event after the history")
}

/// `decide_latency`'s denying probe: the allowing probe moved to the server and session of the
/// latest `blocked0` Login in the history.
pub fn deny_probe() -> GenEvent {
    let login = history()
        .into_iter()
        .rev()
        .find(|event| event.user == "blocked0")
        .expect("a blocked0 Login in the history");
    GenEvent {
        server: login.server,
        session: login.session,
        ..allow_probe()
    }
}
