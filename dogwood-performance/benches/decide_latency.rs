//! Sequential reference/local decisions and server submission batches, across policy count
//! (10 / 100 / 1000) and session pinning.
//!
//! # How a decision is measured
//!
//! Reference and local iterations submit the same decision after the same fixed history. Server
//! iterations submit a fixed batch and flush it, so periodic durability includes
//! real fsyncs rather than measuring only a fresh engine's unsynced fast path.
//! Server time is per batch; its throughput is per submission. Both durability
//! modes traverse the same history depths, with setup and teardown untimed.
//! The local lane uses the incremental engine without encoding or storage.
//!
//! History grows during each server batch, but is rebuilt before the next one.
//! This measures a fixed range of depths rather than a continuously growing trace.
//!
//! # Why the verdict cross-check comes first
//!
//! Before any timing, the two engines are run over the same stream and their
//! verdict *shapes* compared. A benchmark of two implementations that disagree is
//! measuring two different computations — and the most likely cause of divergence
//! here is a workload bug (a field written to one bag but not the other), which
//! would silently make every correlation fail and turn this into a benchmark of the
//! non-matching path. The check makes that failure loud.

use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};

use dogwood_language::Authorizer;
use dogwood_local_engine::{Durability, LocalTemporalEngine};
use dogwood_performance::driver::{ServerHarness, fsync_floor, run_reference, to_event, to_wire};
use dogwood_performance::workload::{GenEvent, POLICY_COUNTS, Pinning, event_stream, lower};

/// Events of history each engine is warmed with before the measured decision.
///
/// Chosen so the reference implementation's rescan is visible but the benchmark
/// still finishes: at 1000 policies its per-decision cost is roughly
/// `policies × history`, so a larger history would make the 1000-policy variant
/// dominate the whole run.
const HISTORY: usize = 200;

/// Distinct sessions in the workload. Load-bearing for the pinning axis: a pin
/// only filters if there is something to filter out, so with one session the
/// pinned variant pays the extra correlation for no benefit, and with many it
/// rejects most of history immediately.
const SESSIONS: usize = 10;

/// Distinct server values. MUST be coprime to `LOGIN_EVERY` — see
/// `workload::event_stream`, where a common factor makes login servers and read
/// servers disjoint and every decision allow.
const SERVERS: usize = 49;

/// One `Login` (history) per this many events; the rest are `Read` decisions.
const LOGIN_EVERY: usize = 5;

const DURABILITY_BATCH: usize = 256;

fn reference_authorizer(count: usize, pinning: Pinning) -> Authorizer {
    Authorizer::new(lower(count, pinning))
}

fn local_authorizer(count: usize, pinning: Pinning) -> Authorizer {
    Authorizer::builder(lower(count, pinning))
        .temporal_engine(LocalTemporalEngine::new())
        .partition_temporal()
        .build()
        .expect("local engine prepares")
}

/// Report the durability floor once, up front. Without it, the server's numbers
/// invite attributing storage cost to the policy engine.
fn report_floor() {
    let floor = fsync_floor(200);
    let per_ms = floor.as_secs_f64() * 1000.0;
    eprintln!("\n─── durability floor on this machine ───");
    eprintln!("  one fsync'd redb append: {per_ms:.3} ms");
    eprintln!("  => EveryEvent per-event latency cannot go below this,");
    eprintln!(
        "     and its single-instance storage ceiling is ~{:.0} events/s.",
        1.0 / floor.as_secs_f64()
    );
    eprintln!("  The reference implementation performs NO durable write, so any");
    eprintln!("  server-vs-reference gap smaller than this is storage, not engine.\n");
}

/// Assert the two implementations agree on the workload, so the timings below
/// describe the same computation.
fn cross_check(pinning: Pinning, durability: Durability) {
    let events = event_stream(HISTORY + DURABILITY_BATCH, SESSIONS, SERVERS, LOGIN_EVERY);
    let reference = run_reference(lower(10, pinning), &events);

    let mut server = ServerHarness::new("xcheck", 10, pinning);
    server
        .state
        .set_durability(durability)
        .expect("set durability");
    let server_verdicts = server.run(&events);
    server.state.flush().expect("flush cross-check");
    let mut local = local_authorizer(10, pinning);
    let local_verdicts: Vec<_> = events
        .iter()
        .map(|event| local.is_authorized(&to_event(event)).map(|r| r.allowed()))
        .collect();
    assert_eq!(
        local_verdicts, server_verdicts,
        "the CPU-only and durable engines must agree"
    );
    assert_eq!(
        local_verdicts, reference,
        "the incremental engine and reference must agree on every event"
    );

    // Compare shape: which events decided, and how many allows. Exact per-event
    // equality is not required because the server assigns its own timestamps
    // while the reference uses the generated ones, so
    // window-edge cases can legitimately differ. Shape equality still catches the
    // failure that matters — a correlation that never matches at all.
    let ref_decided: Vec<bool> = reference.iter().map(|v| v.is_some()).collect();
    let srv_decided: Vec<bool> = server_verdicts.iter().map(|v| v.is_some()).collect();
    assert_eq!(
        ref_decided,
        srv_decided,
        "{}: the two engines disagree about WHICH events decide — the workload is \
         malformed, not the engines",
        pinning.label()
    );

    let ref_allows = reference.iter().filter(|v| **v == Some(true)).count();
    let srv_allows = server_verdicts.iter().filter(|v| **v == Some(true)).count();
    assert_eq!(
        ref_allows,
        srv_allows,
        "{}: allow counts differ (reference {ref_allows}, server {srv_allows}) — \
         the engines are computing different things",
        pinning.label()
    );

    // A workload where nothing ever matches would measure only the failure path,
    // and a workload where everything matches would never exercise the scan. Both
    // are silent failures, so require a genuine mix.
    let decisions = reference.iter().filter(|v| v.is_some()).count();
    assert!(
        ref_allows > 0 && ref_allows < decisions,
        "{}: workload must produce a MIX of allow/deny (got {ref_allows} allows of \
         {decisions} decisions); a uniform workload measures one code path only",
        pinning.label()
    );
}

/// Confirm the pinned variant really is pinned — that the schema registers a
/// partition key rather than merely correlating predicates.
fn assert_pin_is_real() {
    use dogwood_server::ShardPlan;
    assert_eq!(
        ShardPlan::from_policies(&lower(10, Pinning::Unpinned)),
        ShardPlan::Unshardable,
        "the unpinned variant must declare no partition key"
    );
    assert!(
        matches!(
            ShardPlan::from_policies(&lower(10, Pinning::PinnedSession)),
            ShardPlan::Sharded { .. }
        ),
        "the pinned variant must register a universal symmetric pin — otherwise \
         the `pinned` axis is measuring nothing"
    );
}

fn bench(c: &mut Criterion) {
    let durability = match std::env::var("DOGWOOD_BENCH_DURABILITY") {
        Err(std::env::VarError::NotPresent) => Durability::EveryEvent,
        Ok(mode) if mode == "every-event" => Durability::EveryEvent,
        Ok(mode) if mode == "periodic" => Durability::Periodic {
            max_events: 32,
            max_interval: Duration::from_millis(10),
        },
        other => panic!("DOGWOOD_BENCH_DURABILITY must be every-event or periodic, got {other:?}"),
    };
    eprintln!("Server benchmark durability: {durability:?}");
    eprintln!(
        "Server time is per {DURABILITY_BATCH}-submit batch including final flush; throughput is submissions/s."
    );
    eprintln!("Periodic acknowledgements can be lost on a crash; EveryEvent does not allow this.");
    report_floor();
    assert_pin_is_real();
    for pinning in [Pinning::Unpinned, Pinning::PinnedSession] {
        cross_check(pinning, durability);
    }

    let events = event_stream(HISTORY, SESSIONS, SERVERS, LOGIN_EVERY);
    let stream = event_stream(HISTORY + DURABILITY_BATCH, SESSIONS, SERVERS, LOGIN_EVERY);
    let submissions = &stream[HISTORY..];
    let local_history: Vec<_> = events.iter().map(to_event).collect();
    // The measured event: the first *decision* after the warm-up history. Taking
    // the stream's last element does not work — index `HISTORY` is a multiple of
    // `LOGIN_EVERY`, hence a history-only `Login`, which yields no verdict and would
    // benchmark the append path instead of the decision path.
    let probe = event_stream(HISTORY + LOGIN_EVERY, SESSIONS, SERVERS, LOGIN_EVERY)
        .into_iter()
        .skip(HISTORY)
        .find(|e| e.decides)
        .expect("a decision event after the history");
    assert!(probe.decides, "the probe event must be a decision point");
    // The allowing probe above never matches a forbid. To time the denying path on the same
    // history, move it to the server and session of the latest preloaded `blocked0` Login, which
    // every rule set (pinned or not) denies. `compare/` times the same two probes on every engine
    // (Dogwood included) in one binary, in combined and separate layouts.
    let login = events
        .iter()
        .rev()
        .find(|e| e.user == "blocked0")
        .expect("a blocked0 Login in the history");
    let deny_probe = GenEvent {
        server: login.server.clone(),
        session: login.session.clone(),
        ..probe.clone()
    };
    let probes = [
        ("", to_event(&probe), true),
        ("-deny", to_event(&deny_probe), false),
    ];

    let mut group = c.benchmark_group("decide");

    for pinning in [Pinning::Unpinned, Pinning::PinnedSession] {
        for count in POLICY_COUNTS {
            let id = format!("{}/{}p", pinning.label(), count);

            // Sample count scales down with policy count. Each sample rebuilds the
            // warm-up history, and at 10k policies that setup costs the reference
            // ~14s — so a flat 20 samples would spend ~10 minutes on those cells
            // alone. The measurements are low-variance (well under 5% spread at every
            // size), so a smaller sample at the large end loses little; the
            // alternative is a benchmark nobody runs.
            group.sample_size(if count >= 10_000 { 10 } else { 20 });

            // ── reference (in-memory, non-durable, rescans history) and local (incremental,
            // no encoding or storage): each timed call records and decides one probe ──
            group.throughput(Throughput::Elements(1));
            for (engine, build) in [
                ("reference", reference_authorizer as fn(_, _) -> _),
                ("local", local_authorizer),
            ] {
                let warm = || {
                    let mut authorizer = build(count, pinning);
                    for event in &local_history {
                        let _ = authorizer.is_authorized(event);
                    }
                    authorizer
                };
                for (suffix, probe, allowed) in &probes {
                    group.bench_function(BenchmarkId::new(format!("{engine}{suffix}"), &id), |b| {
                        // Untimed, and only for selected benchmarks: the probe's intended verdict.
                        let verdict = warm().is_authorized(probe).map(|r| r.allowed());
                        assert_eq!(verdict, Some(*allowed), "{engine}{suffix} probe at {id}");
                        b.iter_batched_ref(
                            warm,
                            |authorizer| {
                                std::hint::black_box(authorizer.is_authorized(probe));
                            },
                            criterion::BatchSize::PerIteration,
                        );
                    });
                }
            }

            // A fixed batch includes periodic fsyncs rather than repeatedly
            // sampling only the first unsynced submission of a fresh engine.
            group.throughput(Throughput::Elements(DURABILITY_BATCH as u64));
            group.bench_with_input(
                BenchmarkId::new("server", &id),
                &(count, pinning),
                |b, &(count, pinning)| {
                    b.iter_batched_ref(
                        || {
                            let mut h = ServerHarness::new("decide", count, pinning);
                            h.state.set_durability(durability).expect("set durability");
                            h.run(&events);
                            h.state.flush().expect("flush preload");
                            h
                        },
                        |harness| {
                            std::hint::black_box(harness.run(submissions));
                            harness.state.flush().expect("flush timed submissions");
                        },
                        criterion::BatchSize::PerIteration,
                    );
                },
            );
        }
    }
    group.finish();
}

criterion_group!(benches, bench);
criterion_main!(benches);

// Keep `to_wire` referenced: it is the server driver's renderer, exercised through
// `ServerHarness`, and naming it here documents that both drivers derive from one
// `GenEvent`.
#[allow(dead_code)]
fn _renderers_share_one_source(e: &dogwood_performance::workload::GenEvent) {
    let _ = to_wire(e);
    let _ = to_event(e);
}
