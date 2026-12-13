# Engine comparison benchmark

Compares Dogwood local with [Junco](https://github.com/junco-org/junco-policy) (`36ca7bb`) and
[TL;DR](https://github.com/anakrish/tldr) (`aff2a8c`, with
[regorus](https://github.com/anakrish/regorus) `optional-vstd` @ `a952f1d`) on the same workload.
The commits are pinned in `scripts/fetch-external.sh`.

## Running

```sh
cd dogwood-performance/compare
./scripts/fetch-external.sh                        # clone the pinned engines into ../.external

# Verdict check: every engine must agree on every event (untimed, ~10 min)
cargo +1.98.1 test --locked --release --test differential

# Quick setup check (a few minutes)
COMPARE_QUICK=1 cargo +1.98.1 bench --locked --bench engines -- --save-baseline quick
./scripts/report.py --baseline quick --sizes 10,100

# Full run (~55 min)
cargo +1.98.1 bench --locked --bench engines -- --save-baseline layouts
./scripts/report.py --baseline layouts --early

# Optional: add the Dogwood reference engine (slow)
COMPARE_REFERENCE=1 cargo +1.98.1 bench --locked --bench engines -- --save-baseline layouts
./scripts/report.py --baseline layouts --reference
```

## Workload

- `N` forbid policies; policy `i` denies a Read if `blocked{i}` logged in to the same server
  (pinned: and the same session) within the last hour. Dogwood adds one Read permit; Junco and
  TL;DR add one Login forbid.
- 200 events are recorded untimed, then the timed probe (event 201) is recorded and decided.
- Timed per instance: Dogwood `is_authorized`; Junco `History::push` + `CompiledPolicy::decide`;
  TL;DR `decide` + `commit`.
- **combined**: one instance holding all `N` policies. **separate**: `N` instances with one
  policy each; the probe goes to every instance and is denied if any denies.
- **allow**: allowed probe. **deny**: denied by `r0`, placed last. **early**: denied by `r0`,
  placed first.
- Junco **last** uses the native `last 1h` window; **cutoff** encodes it as
  `timestamp >= now - 3600`.

## Results

AMD Ryzen 9 8945HX (16 threads), Linux 7.0, Rust 1.98.1. Criterion mean, 20 samples,
3 s warm-up, 5 s measurement. Ratios are relative to Dogwood local in the same row.

### Fixed per-call cost (N = 0, allow probe, combined)

Cost of one record+decide with no temporal policies: API/front-end overhead paid once
per call; in the separate layout it is paid once per instance.

| Pinning | Dogwood local | Junco last | Junco cutoff | TL;DR |
|---|---|---|---|---|
| unpinned | 32.4 µs (1.00×, baseline) | 0.48 µs (68.2× faster) | 0.50 µs (64.6× faster) | 0.12 µs (273.6× faster) |
| pinned | 32.9 µs (1.00×, baseline) | 0.50 µs (65.8× faster) | 0.50 µs (65.3× faster) | 0.12 µs (265.7× faster) |

### Total eval time per event, with ratio to Dogwood local in the same row

| Probe | Layout | Pinning | N | Dogwood local | Junco last | Junco cutoff | TL;DR |
|---|---|---|---|---|---|---|---|
| allow | combined | unpinned | 10 | 41.5 µs (1.00×, baseline) | 30.8 µs (1.35× faster) | 28.2 µs (1.47× faster) | 1.15 µs (36.0× faster) |
| allow | combined | unpinned | 100 | 141 µs (1.00×, baseline) | 307 µs (2.2× slower) | 274 µs (1.94× slower) | 9.44 µs (15.0× faster) |
| allow | combined | unpinned | 1,000 | 1,205 µs (1.00×, baseline) | 3,214 µs (2.7× slower) | 2,890 µs (2.4× slower) | 122 µs (9.9× faster) |
| allow | combined | pinned | 10 | 46.2 µs (1.00×, baseline) | 31.2 µs (1.48× faster) | 28.6 µs (1.62× faster) | 1.53 µs (30.2× faster) |
| allow | combined | pinned | 100 | 172 µs (1.00×, baseline) | 307 µs (1.78× slower) | 280 µs (1.62× slower) | 12.8 µs (13.5× faster) |
| allow | combined | pinned | 1,000 | 2,141 µs (1.00×, baseline) | 3,198 µs (1.49× slower) | 3,641 µs (1.70× slower) | 170 µs (12.6× faster) |
| allow | separate | unpinned | 10 | 329 µs (1.00×, baseline) | 36.9 µs (8.9× faster) | 32.4 µs (10.1× faster) | 2.43 µs (135.4× faster) |
| allow | separate | unpinned | 100 | 3,214 µs (1.00×, baseline) | 438 µs (7.3× faster) | 371 µs (8.7× faster) | 23.5 µs (137.0× faster) |
| allow | separate | unpinned | 1,000 | 37,941 µs (1.00×, baseline) | 8,432 µs (4.5× faster) | 4,339 µs (8.7× faster) | 320 µs (118.7× faster) |
| allow | separate | pinned | 10 | 340 µs (1.00×, baseline) | 36.7 µs (9.3× faster) | 32.6 µs (10.4× faster) | 2.80 µs (121.2× faster) |
| allow | separate | pinned | 100 | 3,478 µs (1.00×, baseline) | 424 µs (8.2× faster) | 343 µs (10.1× faster) | 27.6 µs (126.2× faster) |
| allow | separate | pinned | 1,000 | 41,184 µs (1.00×, baseline) | 7,585 µs (5.4× faster) | 4,396 µs (9.4× faster) | 361 µs (114.0× faster) |
| deny | combined | unpinned | 10 | 41.9 µs (1.00×, baseline) | 28.4 µs (1.47× faster) | 26.1 µs (1.60× faster) | 1.17 µs (35.6× faster) |
| deny | combined | unpinned | 100 | 143 µs (1.00×, baseline) | 299 µs (2.1× slower) | 274 µs (1.91× slower) | 9.76 µs (14.7× faster) |
| deny | combined | unpinned | 1,000 | 1,218 µs (1.00×, baseline) | 3,125 µs (2.6× slower) | 2,882 µs (2.4× slower) | 124 µs (9.8× faster) |
| deny | combined | pinned | 10 | 48.3 µs (1.00×, baseline) | 30.7 µs (1.57× faster) | 26.5 µs (1.83× faster) | 1.60 µs (30.1× faster) |
| deny | combined | pinned | 100 | 178 µs (1.00×, baseline) | 308 µs (1.72× slower) | 277 µs (1.55× slower) | 13.0 µs (13.7× faster) |
| deny | combined | pinned | 1,000 | 2,249 µs (1.00×, baseline) | 3,153 µs (1.40× slower) | 2,952 µs (1.31× slower) | 175 µs (12.9× faster) |
| deny | separate | unpinned | 10 | 326 µs (1.00×, baseline) | 34.2 µs (9.5× faster) | 31.4 µs (10.4× faster) | 2.38 µs (137.1× faster) |
| deny | separate | unpinned | 100 | 3,322 µs (1.00×, baseline) | 436 µs (7.6× faster) | 348 µs (9.5× faster) | 23.7 µs (140.4× faster) |
| deny | separate | unpinned | 1,000 | 37,630 µs (1.00×, baseline) | 7,661 µs (4.9× faster) | 5,055 µs (7.4× faster) | 316 µs (119.3× faster) |
| deny | separate | pinned | 10 | 338 µs (1.00×, baseline) | 34.8 µs (9.7× faster) | 30.9 µs (10.9× faster) | 2.93 µs (115.4× faster) |
| deny | separate | pinned | 100 | 3,462 µs (1.00×, baseline) | 423 µs (8.2× faster) | 340 µs (10.2× faster) | 28.0 µs (123.6× faster) |
| deny | separate | pinned | 1,000 | 41,195 µs (1.00×, baseline) | 7,457 µs (5.5× faster) | 4,634 µs (8.9× faster) | 363 µs (113.3× faster) |

### Marginal cost per policy (combined): (time at N - fixed per-call cost) / N

| Probe | Pinning | N | Dogwood local | Junco last | Junco cutoff | TL;DR |
|---|---|---|---|---|---|---|
| allow | unpinned | 10 | 905 ns (1.00×, baseline) | 3,031 ns (3.3× slower) | 2,767 ns (3.1× slower) | 103 ns (8.8× faster) |
| allow | unpinned | 100 | 1,088 ns (1.00×, baseline) | 3,068 ns (2.8× slower) | 2,738 ns (2.5× slower) | 93.2 ns (11.7× faster) |
| allow | unpinned | 1,000 | 1,173 ns (1.00×, baseline) | 3,214 ns (2.7× slower) | 2,890 ns (2.5× slower) | 122 ns (9.6× faster) |
| allow | pinned | 10 | 1,335 ns (1.00×, baseline) | 3,069 ns (2.3× slower) | 2,806 ns (2.1× slower) | 141 ns (9.5× faster) |
| allow | pinned | 100 | 1,395 ns (1.00×, baseline) | 3,065 ns (2.2× slower) | 2,792 ns (2.0× slower) | 127 ns (11.0× faster) |
| allow | pinned | 1,000 | 2,108 ns (1.00×, baseline) | 3,198 ns (1.52× slower) | 3,640 ns (1.73× slower) | 170 ns (12.4× faster) |
| deny | unpinned | 10 | 948 ns (1.00×, baseline) | 2,795 ns (2.9× slower) | 2,561 ns (2.7× slower) | 106 ns (9.0× faster) |
| deny | unpinned | 100 | 1,107 ns (1.00×, baseline) | 2,984 ns (2.7× slower) | 2,732 ns (2.5× slower) | 96.5 ns (11.5× faster) |
| deny | unpinned | 1,000 | 1,186 ns (1.00×, baseline) | 3,124 ns (2.6× slower) | 2,882 ns (2.4× slower) | 124 ns (9.6× faster) |
| deny | pinned | 10 | 1,546 ns (1.00×, baseline) | 3,020 ns (1.95× slower) | 2,597 ns (1.68× slower) | 148 ns (10.4× faster) |
| deny | pinned | 100 | 1,454 ns (1.00×, baseline) | 3,070 ns (2.1× slower) | 2,767 ns (1.90× slower) | 129 ns (11.3× faster) |
| deny | pinned | 1,000 | 2,216 ns (1.00×, baseline) | 3,152 ns (1.42× slower) | 2,952 ns (1.33× slower) | 174 ns (12.7× faster) |

### Early exit (combined layout): deny probe with r0 first

Junco and TL;DR stop at r0; Dogwood evaluates every forbid in either order.

| Pinning | N | Dogwood local | Junco last | Junco cutoff | TL;DR |
|---|---|---|---|---|---|
| unpinned | 10 | 41.7 µs (1.00×, baseline) | 1.37 µs (30.4× faster) | 1.25 µs (33.4× faster) | 0.37 µs (112.5× faster) |
| unpinned | 100 | 140 µs (1.00×, baseline) | 1.70 µs (82.6× faster) | 1.48 µs (94.5× faster) | 0.45 µs (312.6× faster) |
| unpinned | 1,000 | 1,207 µs (1.00×, baseline) | 3.41 µs (353.8× faster) | 2.51 µs (480.1× faster) | 0.81 µs (1,484.3× faster) |
| pinned | 10 | 50.5 µs (1.00×, baseline) | 2.24 µs (22.5× faster) | 1.48 µs (34.0× faster) | 0.52 µs (97.6× faster) |
| pinned | 100 | 175 µs (1.00×, baseline) | 3.16 µs (55.4× faster) | 3.12 µs (56.1× faster) | 0.75 µs (234.1× faster) |
| pinned | 1,000 | 2,081 µs (1.00×, baseline) | 6.13 µs (339.2× faster) | 6.02 µs (345.6× faster) | 2.18 µs (952.5× faster) |

Noise: 95% CI half-width of the mean, as % of it, over 128 cells: median 1.1%, max 26.5% (junco-last-combined-deny-early/unpinned_100p).
