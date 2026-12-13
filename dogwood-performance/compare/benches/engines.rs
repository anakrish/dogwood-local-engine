//! Every engine on `decide_latency`'s workload, in one binary, in two deployment layouts.
//!
//! Engines: Dogwood local (configured as `decide_latency` configures it), Junco with native
//! `last 1h` windows and with the cutoff encoding, and TL;DR. Dogwood's reference engine is
//! opt-in (`COMPARE_REFERENCE=1`): its untimed setup (rebuild and preload, which rescans history)
//! takes seconds per iteration at N = 1000 and dominates the run. The differential test always
//! checks it.
//!
//! Layouts, for `N` temporal forbid policies:
//! - `combined`: one instance whose policy set holds all `N` policies (one Dogwood authorizer,
//!   one Junco compiled policy and history, one TL;DR policy).
//! - `separate`: `N` independent instances, each holding one policy (`r{i}`, with the engine's
//!   Login handling and, for Dogwood, the Read permit) and its own state. Every event is
//!   delivered to every instance, which records and decides it; the event is denied if any
//!   instance denies. No instance is skipped, since each must record the event anyway.
//!
//! Probes, after the same 200-event preload:
//! - `allow`: event 201, which no rule denies; every rule is evaluated.
//! - `deny`: event 201 moved to the latest `blocked0` Login's server and session, with `r0`
//!   placed last in every engine's combined policy set, so Junco and TL;DR (which stop at the
//!   first violated rule) evaluate every rule, as Dogwood always does: equal work. In the separate
//!   layout every instance runs anyway.
//! - `deny-early` (combined only): the same probe with `r0` first, so Junco and TL;DR stop at it.
//!   Dogwood evaluates every forbid in either order; its `deny-early` lanes are a control.
//! - `allow` at `0p` (combined): only Dogwood's Read permit, or only Junco's and TL;DR's Login
//!   rule; the engine's fixed cost per event.
//!
//! Timed, per instance: Dogwood `Authorizer::is_authorized(&event)` (temporal record and
//! evaluation, Cedar request and entity construction, Cedar evaluation, `Response`), reduced to a
//! verdict and dropped; Junco `History::push(record.clone())` (the API takes the record by value)
//! and `CompiledPolicy::decide`; TL;DR `Policy::decide` then `Policy::commit`. Plus, in the
//! separate layout, the loop over instances and the verdict combination.
//!
//! Untimed: converting generated events to each engine's native input (once, before any lane),
//! building the engines and the preload (Criterion's `iter_batched_ref` setup, which also runs
//! every rule's decision path, so nothing is compiled lazily in the timed call), and dropping the
//! state and the returned verdict (`iter_batched_ref` drops both after stopping the clock). State
//! is rebuilt for every iteration (`BatchSize::PerIteration`). Each lane's probe verdict is
//! checked before it is timed.
//!
//! Every lane shares this binary's compiler, dependencies, system allocator, and one Criterion
//! configuration: 20 samples, 3 s warm-up, 5 s measurement, flat sampling.
//!
//! `COMPARE_QUICK=1` is a wiring check that takes a couple of minutes: 10 samples, 0.2 s warm-up,
//! 0.5 s measurement, N in {0, 10, 100}; every layout, pinning, probe and verdict check is kept.
//! Save it under its own baseline (`--save-baseline quick`); its numbers are not results.

use std::hint::black_box;
use std::time::Duration;

use criterion::measurement::WallTime;
use criterion::{
    BatchSize, BenchmarkGroup, BenchmarkId, Criterion, SamplingMode, Throughput, criterion_group,
    criterion_main,
};
use dogwood_compare::dogwood::{self, Kind, Lowerer};
use dogwood_compare::junco::{self, Encoding};
use dogwood_compare::{Fleet, Layout, Observer, Order, allow_probe, deny_probe, history, tldr};
use dogwood_performance::workload::{GenEvent, Pinning};

const COUNTS: [usize; 3] = [10, 100, 1000];
const QUICK_COUNTS: [usize; 2] = [10, 100];

/// Reads a `0`/`1` switch from the environment; unset means off.
fn switch(name: &str) -> bool {
    match std::env::var(name).as_deref() {
        Ok("1") => true,
        Err(std::env::VarError::NotPresent) | Ok("0" | "") => false,
        other => panic!("{name} must be 0 or 1, got {other:?}"),
    }
}

/// A probe: lane suffix, event, combined-layout rule order, expected verdict.
struct Probe {
    name: &'static str,
    event: GenEvent,
    order: Order,
    allowed: bool,
}

fn probes(layout: Layout, count: usize) -> Vec<Probe> {
    let mut probes = vec![Probe {
        name: "allow",
        event: allow_probe(),
        order: Order::Dogwood,
        allowed: true,
    }];
    if count > 0 {
        probes.push(Probe {
            name: "deny",
            event: deny_probe(),
            order: Order::R0Last,
            allowed: false,
        });
        if layout == Layout::Combined {
            probes.push(Probe {
                name: "deny-early",
                event: deny_probe(),
                order: Order::Dogwood,
                allowed: false,
            });
        }
    }
    probes
}

/// Times one lane: `build` makes fresh engine state, which is preloaded untimed; the routine
/// observes `probe`.
fn lane<E: Observer>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    id: &str,
    build: impl Fn() -> E,
    preload: &[E::Input],
    probe: &E::Input,
    allowed: bool,
) {
    let warm = || {
        let mut engine = build();
        for event in preload {
            black_box(engine.observe_prepared(event));
        }
        engine
    };
    group.bench_function(BenchmarkId::new(name, id), |b| {
        assert_eq!(warm().observe_prepared(probe), allowed, "{name} at {id}");
        b.iter_batched_ref(
            warm,
            |engine| black_box(engine.observe_prepared(black_box(probe))),
            BatchSize::PerIteration,
        );
    });
}

/// Every probe of one engine at one size, in one layout. `combined(order)` builds the combined
/// layout; `single(i)` builds instance `i` of the separate layout; `prepare(event, seq)` converts a
/// generated event (sequence numbers start at 1) to the engine's input.
#[allow(clippy::too_many_arguments)]
fn engine<E: Observer>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    label: &str,
    layout: Layout,
    pinning: Pinning,
    count: usize,
    prepare: impl Fn(&GenEvent, u64) -> E::Input,
    combined: impl Fn(Order) -> E,
    single: impl Fn(usize) -> E,
) {
    let seq = |index: i64| u64::try_from(index + 1).expect("seq fits u64");
    let preload: Vec<_> = history()
        .iter()
        .map(|event| prepare(event, seq(event.ts)))
        .collect();
    let id = format!("{}/{count}p", pinning.label());
    for probe in probes(layout, count) {
        let name = format!("{label}-{}-{}", layout.label(), probe.name);
        let input = prepare(&probe.event, seq(probe.event.ts));
        match layout {
            Layout::Combined => lane(
                group,
                &name,
                &id,
                || combined(probe.order),
                &preload,
                &input,
                probe.allowed,
            ),
            Layout::Separate => lane(
                group,
                &name,
                &id,
                || Fleet((0..count).map(&single).collect()),
                &preload,
                &input,
                probe.allowed,
            ),
        }
    }
}

fn bench(c: &mut Criterion) {
    let quick = switch("COMPARE_QUICK");
    let (samples, warm_up, measurement, counts) = if quick {
        (
            10,
            Duration::from_millis(200),
            Duration::from_millis(500),
            &QUICK_COUNTS[..],
        )
    } else {
        (
            20,
            Duration::from_secs(3),
            Duration::from_secs(5),
            &COUNTS[..],
        )
    };
    let mut group = c.benchmark_group("compare");
    group
        .sample_size(samples)
        .warm_up_time(warm_up)
        .measurement_time(measurement)
        .sampling_mode(SamplingMode::Flat)
        .throughput(Throughput::Elements(1));
    let kinds: &[Kind] = if switch("COMPARE_REFERENCE") {
        &[Kind::Local, Kind::Reference]
    } else {
        &[Kind::Local]
    };
    let layouts = |count: usize| {
        if count == 0 {
            vec![Layout::Combined]
        } else {
            vec![Layout::Combined, Layout::Separate]
        }
    };
    for pinning in [Pinning::Unpinned, Pinning::PinnedSession] {
        let pinned = pinning == Pinning::PinnedSession;
        let lowerer = Lowerer::new(pinning);
        for count in [0].into_iter().chain(counts.iter().copied()) {
            for layout in layouts(count) {
                for &kind in kinds {
                    engine(
                        &mut group,
                        kind.label(),
                        layout,
                        pinning,
                        count,
                        |event, _| dogwood::prepare(event),
                        |order| dogwood::Engine::new(kind, lowerer.lower(order.indices(count))),
                        |index| dogwood::Engine::single(kind, &lowerer, index),
                    );
                }
                for encoding in [Encoding::Last, Encoding::Cutoff] {
                    engine(
                        &mut group,
                        encoding.label(),
                        layout,
                        pinning,
                        count,
                        |event, _| junco::Prepared::new(encoding, event),
                        |order| junco::Engine::new(encoding, count, pinned, order),
                        |index| junco::Engine::single(encoding, index, pinned),
                    );
                }
                engine(
                    &mut group,
                    "tldr",
                    layout,
                    pinning,
                    count,
                    tldr::prepare,
                    |order| tldr::Engine::new(count, pinned, order),
                    |index| tldr::Engine::single(index, pinned),
                );
            }
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);
