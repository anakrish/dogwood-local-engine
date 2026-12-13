# dogwood-performance

Benchmark harness comparing Dogwood's engine implementations. Currently: the
**in-memory reference** (`InMemoryTemporalEngine`, the correctness oracle) against
the **durable server** (`dogwood-server`), across policy count (10 / 100 / 1000 /
10 000), session pinning (on / off, by predicate shape), and concurrent request rate
(1 → 500 rps).

> This file is the harness: how to run it and why each benchmark is built the way it is.

## Running it

```text
# Sequential reference decisions and server submission batches (criterion).
cargo bench -p dogwood-performance --bench decide_latency

# Compare the same in-process server workload with fsync every event and
# periodic durability (32 events / 10 ms). Server timings cover 256 submissions
# and a final flush; throughput is submissions/second. Periodic acknowledgements
# have weaker crash guarantees. Filter out the reference and 10 000-policy cases.
DOGWOOD_BENCH_DURABILITY=every-event cargo bench -p dogwood-performance --bench decide_latency -- \
    'decide/server/.*/(10|100|1000)p$' --save-baseline every-event
DOGWOOD_BENCH_DURABILITY=periodic cargo bench -p dogwood-performance --bench decide_latency -- \
    'decide/server/.*/(10|100|1000)p$' --save-baseline periodic

# Matched CPU-only reference/local evaluation after 200 history events, with no
# encoding, log transactions, or syncs. Each timed call records and decides one
# prebuilt Read: event 201, which every rule set allows, or (`-deny`) the same
# Read moved to the latest blocked0 Login's server and session, which every rule
# set denies. `compare/` (below) times the same two probes on every engine, Dogwood's
# included, in one binary.
cargo bench -p dogwood-performance --bench decide_latency -- \
    '^decide/(reference|local)(-deny)?/.*/(10|100|1000)p$'

# Does pinning help? Sweeps balanced session count against predicate shape.
cargo bench -p dogwood-performance --bench pinning_sessions

# Policy installation cost: lower / validate / prepare monitors.
cargo bench -p dogwood-performance --bench install_policies

# Snapshot decode/restore latency through 65,536 retained records.
cargo bench -p dogwood-performance --bench snapshot_restore

# Compare a decoder change against a saved Criterion baseline.
cargo bench -p dogwood-performance --bench snapshot_restore -- \
    --save-baseline before
cargo bench -p dogwood-performance --bench snapshot_restore -- \
    --baseline before

# Open-loop concurrency: offer a fixed rate, report the latency distribution.
cargo run --release -p dogwood-performance --bin load -- \
    --policies 10,100,1000 --rates 1,10,100,500 --seconds 5 --clients 16
```

The load harness scales its client count down to the offered rate, so low rates are
honest: at 1 rps it uses one client, because a fixed pool of 16 would each have to
send at least one request and would silently offer 16× the requested load.

## Junco and TL;DR (`compare/`)

`compare/` runs the matched reference/local workload above on two other engines, pinned to
exact commits: [Junco](https://github.com/junco-org/junco-policy) and
[TL;DR](https://github.com/anakrish/tldr) (with the
[regorus](https://github.com/anakrish/regorus) `optional-vstd` branch it depends on). It is a
standalone Cargo workspace, not a member of this one, so this workspace's builds and lockfile
never need the external sources. `compare/scripts/fetch-external.sh` declares the pinned
commits, clones them into `.external/` (git-ignored) under the sibling names TL;DR's manifest
expects, checks each out detached, and verifies it; rerunning it is cheap.

```text
cd dogwood-performance/compare
./scripts/fetch-external.sh

# Untimed differential check: Dogwood local and reference, Junco (native `last 1h` windows and
# the older cutoff encoding), and TL;DR observe the same events in both layouts (below), the
# combined layout in both rule orders, and every verdict must agree: the 456-event stream with
# 10 and with 7 sessions, the timed allow/deny probes after the 200-event preload, and targeted
# Reads (session and server mismatch, ages 1 / 3600 / 3601 s, `blocked{N-1}`, an out-of-range and
# a plain user), for N = 10 / 100 / 1000, unpinned and pinned. About 10 minutes.
cargo +1.98.1 test --locked --release

# Every engine in one bench binary, so they share the compiler, dependencies, allocator and
# Criterion settings (20 samples, 3 s warm-up, 5 s measurement, flat sampling). Lanes
# `compare/<engine>-<layout>-<probe>/<pinning>/<N>p`: engines `dogwood-local`, `junco-last`,
# `junco-cutoff`, `tldr`; layouts `combined`, `separate`; probes `allow`, `deny` (equal work),
# `deny-early` (combined only); plus `combined-allow` at 0p, each engine's fixed cost. About 35
# minutes; the separate Dogwood lanes at N = 1000 take ~8 s per (untimed) setup.
cargo +1.98.1 bench --locked --bench engines -- --save-baseline layouts

# Dogwood's reference engine is opt-in: its untimed rebuild and preload (it rescans history)
# takes seconds per iteration at N = 1000 and would dominate the run. The differential test
# always checks it.
COMPARE_REFERENCE=1 cargo +1.98.1 bench --locked --bench engines -- --save-baseline layouts

# Quick wiring check before a full run (a couple of minutes): 10 samples, 0.2 s warm-up, 0.5 s
# measurement, N in {0, 10, 100}, every layout, pinning, probe and verdict check. Its numbers
# are not results; keep them in their own baseline.
COMPARE_QUICK=1 cargo +1.98.1 bench --locked --bench engines -- --save-baseline quick
./scripts/report.py --baseline quick --sizes 10,100

# Consolidated view, Dogwood local as baseline: first each engine's fixed per-call cost (the
# N = 0 lanes: one record+decide with no temporal policies, paid once per instance in the
# separate layout); then one table, rows = probe x layout x pinning x N, each cell the total
# time per event and its ratio to Dogwood local in the same row; then the marginal cost per
# policy in the combined layout, (time at N - fixed cost) / N; with a legend. `--early` adds
# the early-exit probe; `--ci` shows CI half-widths; `--reference` adds a Dogwood reference
# column; `--sizes` picks N; `--view detail` prints the older per-probe tables (per-policy ns,
# selected ratios).
./scripts/report.py --baseline layouts

# Where Dogwood's time goes: `is_authorized` split into temporal observe / evaluate, Cedar
# evaluation, and the rest (request, entity store, response), per layout.
cargo +1.98.1 bench --locked --bench breakdown
```

Two deployment layouts of `N` policies:

- **combined**: one instance whose policy set holds all `N` (one Dogwood `Authorizer`, one Junco
  `CompiledPolicy` and `History`, one TL;DR `Policy`), with one shared state;
- **separate**: `N` independent instances, each holding one policy (plus Dogwood's Read permit,
  or Junco's and TL;DR's Login rule) and its own state, each preloaded with the same events.
  The timed probe goes to every instance, each records and decides it, and the event is denied
  if any instance denies. No instance is skipped after a deny, since each must record the event,
  so this layout has no early-exit probe.

Each timed iteration records and decides one prebuilt event after the same 200-event preload as
the reference/local lanes in `decide_latency`. Timed, per instance: Dogwood
`Authorizer::is_authorized(&event)` (reduced to a verdict; the `Response` is dropped inside the
timed region); Junco `History::push(record.clone())` (`push` takes the record by value, so the
clone is a real per-instance cost) and `CompiledPolicy::decide`; TL;DR `Policy::decide` then
`Policy::commit` (unconditionally: Dogwood records denied events too, whereas TL;DR's `check`
commits only allowed ones). Untimed: converting generated events to each engine's input (once),
rule loading and compilation, the preload (which runs every rule's decision path, so nothing
compiles lazily in the timed call), and dropping state (Criterion's `iter_batched_ref` drops the
state and the returned verdict after stopping the clock). Each lane checks its probe's verdict
before timing. Login's default deny is an explicit forbid in Junco and TL;DR. Junco and TL;DR
return at the first violated rule, whereas Dogwood evaluates every forbid: the `deny` probe
places `r0` last in every engine's combined policy set (Dogwood's included), so every rule runs,
and `deny-early` places it first. TL;DR's caps are its defaults except `rules` (2,048; the
default is 64) and `bytes` (1 GiB); at 1,000 rules the policy estimates under 10 MB, so nothing
is refused.

Remaining asymmetries: Dogwood's `is_authorized` also builds and evaluates a Cedar request (the
context from the temporal leaf values, the entity store with the schema's action entities, and
Cedar evaluation of every lowered policy) and returns a `Response` with diagnostics; Junco and
TL;DR decide directly from their rule state. `benches/breakdown.rs` measures that share. This
crate's lockfile pins `smallvec` 1.16.2 (Junco requires `=1.16.2`) where the main workspace has
1.16.6, so Dogwood's `rhai` and `parking_lot_core` build against it here.

Junco's `last 1h` keeps only events with `_timestamp + 3600 >= now`, the same closed window as
Dogwood's `formerly within 1h`; this crate sets `_timestamp` from the generated timestamp, as
Junco's own window tests do, and drives `CompiledPolicy` directly because `RulePolicy` stamps the
wall clock and appends only granted events. The `junco-cutoff` lane keeps the encoding used
before Junco had windows (`timestamp >= start`, with the candidate's timestamp slot holding
`now - 3600`). The pinned Junco is also checked out as `junco-policy-main`, the name TL;DR's
benchmark-only `junco-oracle` crate expects; this crate does not build that crate.

## Read this before reading any number

**The two implementations do different amounts of work by design.** A naive
"which is faster" reading is wrong in both directions:

- The **server `fsync`s every event before answering.** Its per-event latency
  cannot go below the storage floor no matter what the engine does. Every harness
  measures and prints that floor so it can be subtracted.
- The **reference is not durable at all**, and rescans history at each decision. It
  wins on small workloads for a reason that does not survive a restart, and loses
  on large ones for an algorithmic reason that *is* a genuine finding.

So: comparisons **within** an implementation across an axis are directly
meaningful. Comparisons **across** implementations are only meaningful once the
durability floor is accounted for.

## Results (16-core Xeon 8259CL @ 2.50GHz, NVMe/ext4, load ~0.2)

Machine-specific; re-run before trusting these. **Durability floor measured at
1.18 ms per fsync'd append → ~845 events/s single-instance ceiling.**

### Per-decision latency (200 events of history)

| policies | reference | server | ratio |
|---|---|---|---|
| 10 | **0.30 ms** | 1.23 ms | reference 4.1× |
| 100 | 2.30 ms | **1.70 ms** | server 1.4× |
| 1000 | 22.3 ms | **6.45 ms** | server 3.5× |
| 10 000 | 233 ms | **72.4 ms** | server 3.2× |

Three findings:

1. **The crossover is between 10 and 100 policies.** Below it the reference is
   faster only because it does not persist anything: at 10 policies the gap
   (0.93 ms) is essentially exactly the measured fsync floor (1.18 ms), i.e. the
   engines' *compute* is comparable and storage is the whole difference.
2. **Above the crossover the server wins on algorithm, not despite it.** The
   reference grows ~780× across the range (0.30 → 233 ms) for 1000× the policies —
   it rescans history per leaf. The server grows ~59× (1.23 → 72.4 ms) and is
   3–3.5× faster from 1000 policies up, *while also* doing a durable write the
   reference never does.
3. **At 10 000 policies, evaluation dominates storage completely.** The server's
   72 ms is ~61× the 1.18 ms fsync floor, so durability has become a rounding error
   and the two engines are being compared on evaluation alone. The server's lead
   holding at 3.2× there is the cleanest evidence that incremental beats rescan.

### Pinning: it depends entirely on predicate shape

The first version of this harness reported "pinning has no measurable effect". That
was true for the policies being benchmarked and **wrong as a general claim** — the
workload had accidentally made the pin redundant. Sweeping predicate shape against
session count (`benches/pinning_sessions.rs`) shows the real picture:

| balanced sessions | broad: unpinned | broad: pinned | speedup |
|---|---|---|---|
| 1 | 4.57 ms | 5.22 ms | **0.88×** (slower) |
| 2 | 4.62 ms | 3.46 ms | 1.34× |
| 4 | 4.54 ms | 2.34 ms | 1.94× |
| 8 | 4.57 ms | 1.91 ms | 2.40× |
| 16 | 4.51 ms | 1.74 ms | 2.60× |
| 32 | 4.62 ms | 1.62 ms | **2.84×** |

Against **selective** predicates, by contrast, pinning is flat at every session
count (~0.92–0.95 ms either way).

The mechanism: a pin filters other sessions' events out of a `formerly` scan, which
only saves work if those rows would otherwise be examined.

- A **selective** predicate (`Login{ input.user: "blocked7" }`) already rejects
  nearly every history row on the literal alone. The pin removes rows that were
  being rejected anyway — pure overhead, no benefit.
- A **broad** predicate (`count … Login{ input.user: _, input.server: _ }`) scans
  *all* logins, so the pin is the only thing confining it.

Two details in that table are worth reading deliberately. At **one session** the pin
is measurably *slower* (0.88×) — nothing to filter, so only its cost remains, which
is the clearest confirmation that the win is filtering and not an artifact. And the
growth is **sub-linear**: 32 sessions give 2.84×, not 32×, because filtering removes
candidate rows but not the per-timepoint walk over the retained window. There is a
floor no amount of filtering removes.

So pinning is worth up to ~2.8× on scan-heavy policies with many concurrent
sessions, and is a small tax on already-selective ones. Its non-performance value
is unchanged and arguably larger: an unforgeable correlation, and the property that
makes the stream partitionable at all.

### Policy installation (what `policy apply` costs)

| policies | generate source | lower | server apply (lower + validate + prepare + persist) |
|---|---|---|---|
| 10 | 1.4 µs | 2.14 ms | **29.3 ms** |
| 100 | 11.4 µs | 7.31 ms | **40.4 ms** |
| 1000 | 105.9 µs | 58.6 ms | **160 ms** |
| 10 000 | ~1.1 ms | 633 ms | **1.77 s** |

Pinning makes no difference here either (within ~1%). Two observations:

- **Sub-linear at small sizes, super-linear at large ones.** 10 → 100 policies
  (10×) costs only 1.38× (29 → 40 ms), because a per-apply floor of roughly 27 ms —
  validator construction and the durable bundle write — is most of what 10 policies
  pay. But that floor is *not* the whole story at scale: subtracting lowering leaves
  27 → 33 → 102 → 1134 ms, so the non-lowering work grows ~42× across the range
  rather than staying constant. By 1000 → 10 000 the total is growing faster than
  linearly (11.0× for 10×), which points at Cedar validation rather than a fixed
  cost.
- **Lowering is not the bottleneck; the server's extra work is.** At 10 policies,
  lowering is 2.1 ms of a 29.3 ms apply; at 10 000 it is 633 ms of 1.77 s. The
  remainder is Cedar validation plus monitor preparation throughout.

160 ms for a 1000-policy swap is comfortably interactive. **1.77 s for 10 000 is
not** — an operator would notice it, and since `apply` validates and swaps
synchronously, that is a real (if tolerable) pause. Worth knowing before anyone
plans a policy set that large.

### Concurrency (5s runs, latency from scheduled start, unpinned)

Rates span the realistic operating region (1–100 rps) and the saturation region
(500 rps), because they answer different questions.

| policies | offered | achieved | p50 | p99 | verdict |
|---|---|---|---|---|---|
| 10 | 1 | 1 | 1.63 ms | 3.73 ms | idle |
| 10 | 10 | 10 | 1.55 ms | 3.79 ms | healthy |
| 10 | 100 | 100 | 1.48 ms | 3.53 ms | healthy |
| 10 | 500 | 500 | 4.00 ms | 10.7 ms | at capacity |
| 100 | 1 | 1 | 2.11 ms | 2.32 ms | idle |
| 100 | 10 | 10 | 2.04 ms | 4.88 ms | healthy |
| 100 | 100 | 100 | 2.21 ms | 4.48 ms | healthy |
| 100 | 500 | **246** | 1653 ms | 5051 ms | **saturated** |
| 1000 | 1 | 1 | 5.44 ms | 7.08 ms | idle |
| 1000 | 10 | 10 | 5.77 ms | 8.21 ms | healthy |
| 1000 | 100 | **97** | 9.08 ms | 171 ms | **at the edge** |
| 1000 | 500 | **35** | 22 825 ms | 64 679 ms | **collapsed** |

**The realistic region is comfortable.** At 1–100 rps with up to 1000 policies, p50
is 1.5–9 ms and p99 stays in single-digit-to-low-double-digit milliseconds. For an
agent making a decision per action, that is not a bottleneck.

**Capacity is set by evaluation, not by the fsync ceiling.** The floor predicts
~835 rps, but actual capacity falls well below it and *drops with policy count*: 10
policies sustain 500 rps, 100 policies saturate before it (246 of 500), and 1000
policies are already at the edge at 100 rps (97 achieved, p99 jumping to 171 ms).
The floor is a ceiling you never reach, not a forecast.

**The cliff is worth seeing.** Below capacity, latency is flat and achieved ≈
offered. Above it, achieved throughput *falls* while latency grows into seconds —
the classic queueing signature, and the reason the harness is open-loop (a closed
loop would have quietly throttled itself and reported healthy latency at 500 rps).

Pinning changes none of this materially on the selective workload the load test
uses, consistent with the pinning results above.

### If you need more throughput

Three levers, in the order they are likely to pay:

1. **Fewer or cheaper policies.** Capacity tracks evaluation cost, and the 1000 →
   100 → 10 progression above shows how directly.
2. **Pinning, on scan-heavy policies with many sessions** — up to ~2.8× per the
   sweep above.
3. **Pin-sharded instances.** This is the only lever that moves
   the fsync ceiling itself, since each partition gets its own log and therefore its
   own append point. The routing layer exists; running N instances does not yet.

**Group-commit is the untested fourth.** Batching the fsync across concurrent
submits would raise the storage ceiling without sharding, but it is not
implemented — so its value here is a hypothesis, not a number.

## Design notes

**Why the concurrency harness is not criterion.** Criterion runs a *closed* loop:
it never issues request N+1 until N returns, so when the server slows it silently
reduces its own offered rate and reports a comfortable latency — never revealing
the cliff above. An open-loop test must hold an offered rate independently of
service time. Latency is measured from each request's **scheduled** start, not its
actual send, so queueing delay is counted (avoiding *coordinated omission*, the
standard way load tests flatter a struggling system).

**Why the reference is not load-tested.** It is a single-threaded, non-durable,
in-process library with no concurrency story. "The reference at 500 rps" would
measure a mutex the harness itself added.

**Guards against measuring nothing.** Benchmarking is unusually easy to get
silently wrong, so the harness asserts its own workload is sound before timing
anything. Three real bugs these caught while building it:

- The first policy generator used a *literal* server (`Login{ input.server: "s0" }`),
  uncorrelated with the request — so once any matching login occurred, every
  subsequent decision denied forever. **0 allows of 60 decisions.**
- After correlating it, the event generator assigned servers `s{i % 50}` with a
  login every 5 events. Since 5 divides 50, login servers were exactly the
  multiples of 5 and read servers exactly the non-multiples — disjoint sets, so no
  read could ever match a login. **0 denies of 160 decisions**, the mirror failure.
  Fixed by making the server pool coprime to the login interval (49).
- The probe event was taken as the stream's last element, which landed on a
  multiple of the login interval — a history-only event yielding no verdict, so the
  "decision latency" benchmark would have measured the append path.

The harness now asserts: both engines agree on which events decide and on the
allow count; the verdict mix is genuinely mixed; the probe decides; and the
"pinned" variant really registers a partition key (`ShardPlan::Sharded`) rather
than silently degrading to unpinned.
