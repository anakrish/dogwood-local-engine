//! Dogwood's local and reference engines, configured as `decide_latency` configures them.
//!
//! - Local: `Authorizer` with `LocalTemporalEngine` and `partition_temporal()`.
//! - Reference: `Authorizer::new`, the in-memory interpreter that rescans its history.
//!
//! One observation is `Authorizer::is_authorized(&event)`: the temporal engine records the event,
//! evaluates the temporal leaves, and the Cedar policy engine decides the request built from the
//! event and the leaf values (including the entity store, with the schema's action entities).

use dogwood_language::{
    Authorizer, Event, LoweredPolicySet, PolicySchema, Response, ServiceSchema,
};
use dogwood_local_engine::LocalTemporalEngine;
use dogwood_performance::driver::to_event;
use dogwood_performance::workload::{ACTION_SCHEMA, GenEvent, Pinning, policy_set_rules};

use crate::Observer;

/// Which Dogwood temporal engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Local,
    Reference,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "dogwood-local",
            Self::Reference => "dogwood-reference",
        }
    }
}

/// The schemas a pinning lowers against, parsed once and reused for every policy set.
pub struct Lowerer {
    service: ServiceSchema,
    policy: PolicySchema,
}

impl Lowerer {
    pub fn new(pinning: Pinning) -> Self {
        Self {
            service: ServiceSchema::builder()
                .event_schema_str(pinning.event_schema())
                .build()
                .expect("service schema builds"),
            policy: PolicySchema::from_cedarschema_str(ACTION_SCHEMA)
                .expect("action schema parses"),
        }
    }

    /// The `Read` permit and the forbids `r{i}` for `i` in `indices`, lowered.
    pub fn lower(&self, indices: impl IntoIterator<Item = usize>) -> LoweredPolicySet {
        LoweredPolicySet::from_str(&policy_set_rules(indices), &self.service, &self.policy)
            .expect("policy set lowers")
    }
}

/// `event` as a Dogwood event.
pub fn prepare(event: &GenEvent) -> Event {
    to_event(event)
}

/// One Dogwood authorizer.
pub struct Engine(Authorizer);

impl Engine {
    pub fn new(kind: Kind, policies: LoweredPolicySet) -> Self {
        Self(match kind {
            Kind::Local => Authorizer::builder(policies)
                .temporal_engine(LocalTemporalEngine::new())
                .partition_temporal()
                .build()
                .expect("local engine prepares"),
            Kind::Reference => Authorizer::new(policies),
        })
    }

    /// The combined layout: all `count` forbids in one policy set.
    pub fn combined(kind: Kind, lowerer: &Lowerer, count: usize) -> Self {
        Self::new(kind, lowerer.lower(0..count))
    }

    /// One instance of the separate layout: the `Read` permit and forbid `r{index}` only.
    pub fn single(kind: Kind, lowerer: &Lowerer, index: usize) -> Self {
        Self::new(kind, lowerer.lower([index]))
    }

    /// The full response, for checks that inspect diagnostics.
    pub fn respond(&mut self, event: &Event) -> Option<Response> {
        self.0.is_authorized(event)
    }
}

impl Observer for Engine {
    type Input = Event;

    /// `is_authorized`; the `Response` is reduced to its verdict and dropped here. Every event in
    /// this workload is a decision event, so `None` (no decision) never occurs; the untimed checks
    /// reject it.
    fn observe_prepared(&mut self, input: &Event) -> bool {
        matches!(self.0.is_authorized(input), Some(response) if response.allowed())
    }
}
