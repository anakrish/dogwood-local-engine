//! Where Dogwood's per-event time goes: `is_authorized` split into its stages, on the `engines`
//! workload (allow probe after the 200-event preload), for the asymmetry Junco and TL;DR do not
//! have (building and deciding a Cedar request).
//!
//! The authorizer is built as in `engines`, but with pass-through wrappers around its temporal
//! engine (`LocalTemporalEngine` or the reference `InMemoryTemporalEngine`) and its policy engine
//! (`CedarPolicyEngine`) that time each call:
//! - `observe`: the temporal engine records the event;
//! - `evaluate`: the temporal engine evaluates every leaf;
//! - `cedar`: Cedar evaluates the request against the lowered policy set;
//! - `other`: the rest of `is_authorized`: building the request context from the leaf values,
//!   the Cedar request, the entity store (the scope entities and the schema's action entities,
//!   rebuilt for every decision), the `Response`, and the wrappers' own clock reads.
//!
//! The reference engine is measured in the combined layout only.
//!
//! Each repetition rebuilds and preloads the state (untimed) and times one probe. Medians over
//! the repetitions, in µs. Not a Criterion bench: run with
//! `cargo +1.98.1 bench --locked --bench breakdown`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dogwood_compare::dogwood::{Kind, Lowerer, prepare};
use dogwood_compare::{Layout, allow_probe, history};
use dogwood_language::cedar::{PolicySet, Schema};
use dogwood_language::{
    AuthorizationDecision, AuthorizationRequest, Authorizer, CedarPolicyEngine, Error, Event,
    EventSignature, InMemoryTemporalEngine, PartitionKey, PolicyEngine, TemporalBindings,
    TemporalEngine, TemporalField,
};
use dogwood_local_engine::LocalTemporalEngine;
use dogwood_performance::workload::Pinning;

#[derive(Default)]
struct Clock {
    observe: AtomicU64,
    evaluate: AtomicU64,
    cedar: AtomicU64,
}

impl Clock {
    fn add(counter: &AtomicU64, start: Instant) {
        let nanos = u64::try_from(start.elapsed().as_nanos()).expect("fits u64");
        counter.fetch_add(nanos, Ordering::Relaxed);
    }

    fn reset(&self) {
        for counter in [&self.observe, &self.evaluate, &self.cedar] {
            counter.store(0, Ordering::Relaxed);
        }
    }

    fn read(counter: &AtomicU64) -> Duration {
        Duration::from_nanos(counter.load(Ordering::Relaxed))
    }
}

struct TimedTemporal<T> {
    inner: T,
    clock: Arc<Clock>,
}

impl<T: TemporalEngine> TemporalEngine for TimedTemporal<T> {
    fn prepare(
        &mut self,
        leaves: &[TemporalField],
        schema: &Schema,
        events: &[EventSignature],
    ) -> Result<(), Error> {
        self.inner.prepare(leaves, schema, events)
    }

    fn observe(&mut self, event: &Event) {
        let start = Instant::now();
        self.inner.observe(event);
        Clock::add(&self.clock.observe, start);
    }

    fn evaluate(&mut self) -> Result<TemporalBindings, String> {
        let start = Instant::now();
        let bindings = self.inner.evaluate();
        Clock::add(&self.clock.evaluate, start);
        bindings
    }

    fn supports_partitioning(&self) -> bool {
        self.inner.supports_partitioning()
    }

    fn set_partition_keys(&mut self, keys: &[PartitionKey]) {
        self.inner.set_partition_keys(keys);
    }
}

struct TimedPolicy {
    inner: CedarPolicyEngine,
    clock: Arc<Clock>,
}

impl PolicyEngine for TimedPolicy {
    fn prepare(&mut self, policies: &PolicySet, schema: &Schema) -> Result<(), Error> {
        self.inner.prepare(policies, schema)
    }

    fn is_authorized(&self, request: AuthorizationRequest<'_>) -> AuthorizationDecision {
        let start = Instant::now();
        let decision = self.inner.is_authorized(request);
        Clock::add(&self.clock.cedar, start);
        decision
    }
}

fn authorizer(
    kind: Kind,
    lowerer: &Lowerer,
    indices: impl IntoIterator<Item = usize>,
    clock: &Arc<Clock>,
) -> Authorizer {
    let builder = Authorizer::builder(lowerer.lower(indices)).policy_engine(TimedPolicy {
        inner: CedarPolicyEngine::new(),
        clock: Arc::clone(clock),
    });
    match kind {
        Kind::Local => builder
            .temporal_engine(TimedTemporal {
                inner: LocalTemporalEngine::new(),
                clock: Arc::clone(clock),
            })
            .partition_temporal(),
        Kind::Reference => builder.temporal_engine(TimedTemporal {
            inner: InMemoryTemporalEngine::new(),
            clock: Arc::clone(clock),
        }),
    }
    .build()
    .expect("authorizer prepares")
}

fn median(values: &mut [Duration]) -> f64 {
    values.sort();
    values[values.len() / 2].as_secs_f64() * 1e6
}

fn main() {
    let preload: Vec<_> = history().iter().map(prepare).collect();
    let probe = prepare(&allow_probe());
    println!(
        "| Engine | Layout | Pinning | N | Reps | Total µs | observe µs | evaluate µs | cedar µs | \
         other µs | cedar+other % |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|");
    for kind in [Kind::Local, Kind::Reference] {
        for pinning in [Pinning::Unpinned, Pinning::PinnedSession] {
            let lowerer = Lowerer::new(pinning);
            for (layout, count) in [
                (Layout::Combined, 0),
                (Layout::Combined, 10),
                (Layout::Combined, 100),
                (Layout::Combined, 1000),
                (Layout::Separate, 10),
                (Layout::Separate, 100),
                (Layout::Separate, 1000),
            ] {
                // The reference's separate layout costs seconds of setup per repetition.
                if kind == Kind::Reference && layout == Layout::Separate {
                    continue;
                }
                let clock = Arc::new(Clock::default());
                let build = || -> Vec<Authorizer> {
                    match layout {
                        Layout::Combined => vec![authorizer(kind, &lowerer, 0..count, &clock)],
                        Layout::Separate => (0..count)
                            .map(|index| authorizer(kind, &lowerer, [index], &clock))
                            .collect(),
                    }
                };
                let mut stages: [Vec<Duration>; 5] = Default::default();
                let budget = Instant::now();
                let mut reps = 0;
                while reps < 200 && (reps < 5 || budget.elapsed() < Duration::from_secs(10)) {
                    let mut instances = build();
                    for event in &preload {
                        for instance in &mut instances {
                            std::hint::black_box(instance.is_authorized(event));
                        }
                    }
                    clock.reset();
                    let start = Instant::now();
                    let mut allowed = true;
                    for instance in &mut instances {
                        allowed &= matches!(
                            instance.is_authorized(std::hint::black_box(&probe)),
                            Some(response) if response.allowed()
                        );
                    }
                    let total = start.elapsed();
                    assert!(allowed, "the allow probe is allowed");
                    let observe = Clock::read(&clock.observe);
                    let evaluate = Clock::read(&clock.evaluate);
                    let cedar = Clock::read(&clock.cedar);
                    let other = total.saturating_sub(observe + evaluate + cedar);
                    for (stage, value) in stages
                        .iter_mut()
                        .zip([total, observe, evaluate, cedar, other])
                    {
                        stage.push(value);
                    }
                    reps += 1;
                }
                let [total, observe, evaluate, cedar, other] = stages.each_mut().map(|s| median(s));
                println!(
                    "| {} | {} | {} | {count} | {reps} | {total:.1} | {observe:.1} | {evaluate:.1} | \
                     {cedar:.1} | {other:.1} | {:.0}% |",
                    kind.label(),
                    layout.label(),
                    pinning.label(),
                    100.0 * (cedar + other) / total
                );
            }
        }
    }
}
