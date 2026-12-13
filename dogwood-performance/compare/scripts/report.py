#!/usr/bin/env python3
"""Five-engine comparison tables from the `engines` bench's Criterion output.

Reads only `compare/target/criterion/compare/<lane>/<pinning>_<N>p/<baseline>/estimates.json`,
written by `cargo bench --bench engines`, where every engine runs in one binary with one
Criterion configuration. Lanes are `<engine>-<layout>-<probe>`.

Views (--view):
  consolidated  (default) one table: rows = probe x layout x pinning x N; columns = engines;
                each cell = time per event and its ratio to Dogwood local in the same row
  detail        per probe, layout and pinning: time per event, time per policy per event,
                and selected speed ratios

The consolidated view starts with each engine's fixed per-call cost (the 0-policy lanes), then
the main table, then the marginal cost per policy in the combined layout. --early adds the
early-exit probe (combined layout only). --sizes selects N (e.g. 10,100 for a quick run).
"""

import argparse
import json
import statistics
import sys
from pathlib import Path

COMPARE = Path(__file__).resolve().parent.parent
ROOT = COMPARE / "target" / "criterion" / "compare"

# (column, lane prefix); Dogwood local is the baseline. Dogwood reference lanes are opt-in in the
# bench (COMPARE_REFERENCE=1) and shown only with --reference.
ENGINES = [
    ("Dogwood local", "dogwood-local"),
    ("Junco last", "junco-last"),
    ("Junco cutoff", "junco-cutoff"),
    ("TL;DR", "tldr"),
]
REFERENCE = ("Dogwood ref", "dogwood-reference")
BASELINE = "Dogwood local"
SIZES = [10, 100, 1000]
PINNINGS = ["unpinned", "pinned"]
LAYOUTS = ["combined", "separate"]
PROBES = ["allow", "deny"]

LEGEND = """\
Engines (one bench binary: same compiler, dependencies, system allocator, Criterion settings)
  Dogwood local  Dogwood Authorizer with LocalTemporalEngine (incremental, in memory, no
                 durability), partitioned by the session pin
  Dogwood ref    (--reference only) Dogwood Authorizer with the reference in-memory engine
                 (rescans history); its lanes run only with COMPARE_REFERENCE=1
  Junco last     Junco CompiledPolicy + History, native `last 1h` window
  Junco cutoff   Junco, window encoded as `timestamp >= now - 3600`
  TL;DR          TL;DR (tldr-policy) Policy

Workload: N temporal forbid policies, policy i = "deny Read if blocked{{i}} logged in to this
server within the last hour (inclusive)"; pinned also requires the same session. Dogwood adds one
Read permit (Login is denied by default); Junco and TL;DR add one Login forbid. A Dogwood policy
is one Junco / TL;DR rule. Every engine first records 200 events (untimed), then the timed probe.

Layouts
  combined  one instance whose policy set holds all N policies, with one shared state
  separate  N independent instances, each with one policy and its own state (each preloaded
            with the same 200 events); the probe is delivered to every instance, each records
            and decides it, and the event is denied if any instance denies (no instance is
            skipped)

Probes
  allow     event 201, allowed: every rule is evaluated
  deny      event 201 moved to the latest blocked0 Login's server and session, denied by r0;
            r0 is placed last in every combined policy set, so Junco and TL;DR (which stop at
            the first violated rule) do the same work as Dogwood (which evaluates every forbid)
  early     (--early) the deny probe with r0 first: Junco and TL;DR stop at r0

Total eval time per event: the Criterion {stat} wall time of one timed region that delivers the
probe to the one instance (combined) or to all N instances in turn (separate; includes the loop
and the any-deny combination). Per instance: Dogwood `is_authorized(&event)` (record, temporal
evaluation, Cedar request/entities/evaluation, Response) reduced to a verdict; Junco
`History::push(record.clone())` + `CompiledPolicy::decide`; TL;DR `decide` + `commit`. Event
conversion to each engine's input, engine construction, preload and teardown are untimed.
Units: µs = microseconds per event (lower is better).
Fixed per-call cost: the allow probe with N = 0 (combined): Dogwood's Read permit only, Junco's
and TL;DR's Login rule only. One record+decide with no temporal policies: the API/front-end
overhead paid once per call; in the separate layout it is paid once per instance (N times).
Marginal cost per policy (combined): (time at N - fixed per-call cost) / N, in ns.
Ratio: cell time / Dogwood local time in the same row; "3.0× slower" takes 3.0 times as long
as Dogwood local, "3.0× faster" takes a third as long. Dogwood local is the baseline (1.00×).
"""


def load(lane, pinning, size, baseline, stat):
    path = ROOT / lane / f"{pinning}_{size}p" / baseline / "estimates.json"
    try:
        estimates = json.loads(path.read_text())
        estimate = estimates[stat]
    except (OSError, KeyError, ValueError):
        return None
    if estimate is None:
        return None
    ci = estimate["confidence_interval"]
    return {
        "us": estimate["point_estimate"] / 1000.0,
        "lo": ci["lower_bound"] / 1000.0,
        "hi": ci["upper_bound"] / 1000.0,
    }


def us(value):
    if value is None:
        return "—"
    mean = value["us"]
    if mean < 10:
        return f"{mean:,.2f} µs"
    if mean < 100:
        return f"{mean:,.1f} µs"
    return f"{mean:,.0f} µs"


def ns_per_policy(value, size):
    if value is None:
        return "—"
    return f"{value['us'] * 1000 / size:,.0f} ns"


def factor(r):
    return f"{r:,.2f}" if r < 2 else f"{r:,.1f}"


def ratio(a, b):
    """`a` compared with `b`."""
    if not a or not b:
        return "—"
    r = a["us"] / b["us"]
    if r >= 1:
        return f"{factor(r)}× slower"
    return f"{factor(1 / r)}× faster"


def ci_pct(value):
    return 100 * (value["hi"] - value["lo"]) / 2 / value["us"]


def cell(value, base, show_ci):
    if value is None:
        return "—"
    text = us(value)
    if show_ci:
        text += f" ±{ci_pct(value):.1f}%"
    if value is base:
        return f"{text} (1.00×, baseline)"
    if base is None:
        return text
    return f"{text} ({ratio(value, base)})"


def table(header, rows):
    print("| " + " | ".join(header) + " |")
    print("|" + "---|" * len(header))
    for row in rows:
        print("| " + " | ".join(row) + " |")


class Results:
    def __init__(self, baseline, stat):
        self.baseline, self.stat = baseline, stat
        self.missing = []
        self.loaded = []

    def get(self, prefix, layout, probe, pinning, size, record=True):
        lane = f"{prefix}-{layout}-{probe}"
        value = load(lane, pinning, size, self.baseline, self.stat)
        if not record:
            return value
        if value is None:
            self.missing.append(f"{lane}/{pinning}_{size}p")
        else:
            self.loaded.append((lane, pinning, size, value))
        return value


def ns(value):
    if value is None:
        return "—"
    if abs(value) < 10:
        return f"{value:,.2f} ns"
    if abs(value) < 100:
        return f"{value:,.1f} ns"
    return f"{value:,.0f} ns"


def consolidated(results, args):
    names = [name for name, _ in ENGINES]
    sizes = args.sizes

    print("## Fixed per-call cost (N = 0, allow probe, combined)\n")
    print(
        "Cost of one record+decide with no temporal policies: API/front-end overhead paid once\n"
        "per call; in the separate layout it is paid once per instance.\n"
    )
    fixed = {}
    rows = []
    for pinning in PINNINGS:
        values = [results.get(p, "combined", "allow", pinning, 0) for _, p in ENGINES]
        fixed.update({(name, pinning): v for (name, _), v in zip(ENGINES, values)})
        rows.append([pinning] + [cell(v, values[0], args.ci) for v in values])
    table(["Pinning"] + names, rows)

    print("\n## Total eval time per event, with ratio to Dogwood local in the same row\n")
    rows = []
    for probe in PROBES:
        for layout in LAYOUTS:
            for pinning in PINNINGS:
                for size in sizes:
                    values = [results.get(p, layout, probe, pinning, size) for _, p in ENGINES]
                    base = values[0]
                    rows.append(
                        [probe, layout, pinning, f"{size:,}"]
                        + [cell(v, base, args.ci) for v in values]
                    )
    table(["Probe", "Layout", "Pinning", "N"] + names, rows)

    print("\n## Marginal cost per policy (combined): (time at N - fixed per-call cost) / N\n")
    rows = []
    for probe in PROBES:
        for pinning in PINNINGS:
            for size in sizes:
                margins = []
                for name, prefix in ENGINES:
                    total = results.get(prefix, "combined", probe, pinning, size, record=False)
                    base = fixed[name, pinning]
                    margins.append(
                        None if total is None or base is None
                        else (total["us"] - base["us"]) * 1000 / size
                    )
                cells = []
                for i, margin in enumerate(margins):
                    text = ns(margin)
                    if margin is None or margins[0] is None:
                        pass
                    elif i == 0:
                        text += " (1.00×, baseline)"
                    elif margin > 0 and margins[0] > 0:
                        text += f" ({ratio({'us': margin}, {'us': margins[0]})})"
                    cells.append(text)
                rows.append([probe, pinning, f"{size:,}"] + cells)
    table(["Probe", "Pinning", "N"] + names, rows)

    if args.early:
        print("\n## Early exit (combined layout): deny probe with r0 first\n")
        print("Junco and TL;DR stop at r0; Dogwood evaluates every forbid in either order.\n")
        rows = []
        for pinning in PINNINGS:
            for size in sizes:
                values = [results.get(p, "combined", "deny-early", pinning, size) for _, p in ENGINES]
                rows.append([pinning, f"{size:,}"] + [cell(v, values[0], args.ci) for v in values])
        table(["Pinning", "N"] + names, rows)


PROBE_TITLES = {
    "allow": "Allowed Read (every rule is evaluated)",
    "deny": "Denied Read, equal work (r0 last, so every rule is evaluated)",
    "deny-early": "Denied Read, early exit (r0 first; Junco and TL;DR stop at it, Dogwood does not)",
}


def detail(results, args):
    names = [name for name, _ in ENGINES]
    for probe in ["allow", "deny", "deny-early"]:
        for layout in LAYOUTS if probe != "deny-early" else ["combined"]:
            for pinning in PINNINGS:
                r = {
                    (name, size): results.get(prefix, layout, probe, pinning, size)
                    for name, prefix in ENGINES
                    for size in args.sizes
                }
                print(f"\n## {PROBE_TITLES[probe]} — {layout}, {pinning}\n")
                print("Time per event (µs, lower is better)\n")
                table(["N policies"] + names, [[str(s)] + [us(r[n, s]) for n in names] for s in args.sizes])
                if probe != "deny-early":
                    print("\nTime per policy per event (ns = time per event / N)\n")
                    table(
                        ["N policies"] + names,
                        [[str(s)] + [ns_per_policy(r[n, s], s) for n in names] for s in args.sizes],
                    )
                print("\nRelative speed (first engine compared with the second)\n")
                header = ["N policies", "Dogwood local vs TL;DR", "Junco last vs Dogwood local"]
                pairs = [("Dogwood local", "TL;DR"), ("Junco last", "Dogwood local")]
                if args.reference:
                    header.append("Dogwood ref vs Dogwood local")
                    pairs.append(("Dogwood ref", "Dogwood local"))
                table(header, [[str(s)] + [ratio(r[a, s], r[b, s]) for a, b in pairs] for s in args.sizes])


def noise(results):
    if not results.loaded:
        return
    widths = sorted((ci_pct(v), f"{lane}/{p}_{s}p") for lane, p, s, v in results.loaded)
    median = statistics.median(w for w, _ in widths)
    print(
        f"\nNoise: 95% CI half-width of the {results.stat}, as % of it, over {len(widths)} cells: "
        f"median {median:.1f}%, max {widths[-1][0]:.1f}% ({widths[-1][1]})."
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--baseline", default="new", help="Criterion baseline (default: new = latest run)")
    parser.add_argument("--view", choices=["consolidated", "detail"], default="consolidated")
    parser.add_argument("--stat", choices=["mean", "median"], default="mean")
    parser.add_argument("--early", action="store_true", help="consolidated: add the early-exit table")
    parser.add_argument(
        "--sizes", default=",".join(map(str, SIZES)),
        type=lambda text: [int(n) for n in text.split(",")],
        help="comma-separated N to show (default: 10,100,1000; quick runs: 10,100)",
    )
    parser.add_argument("--ci", action="store_true", help="show each cell's 95%% CI half-width")
    parser.add_argument("--no-legend", action="store_true", help="omit the legend")
    parser.add_argument(
        "--reference", action="store_true",
        help="add a Dogwood reference column (bench run with COMPARE_REFERENCE=1)",
    )
    args = parser.parse_args()
    if args.reference:
        ENGINES.insert(1, REFERENCE)

    results = Results(args.baseline, args.stat)
    if not args.no_legend:
        print(LEGEND.format(stat=args.stat))
    print(f"Criterion baseline: {args.baseline}; statistic: {args.stat}\n")
    if args.view == "consolidated":
        consolidated(results, args)
    else:
        detail(results, args)
    noise(results)
    if results.missing:
        print(f"\n{len(results.missing)} result(s) missing, e.g. {results.missing[0]}; run "
              "`cargo bench --bench engines` with this baseline.", file=sys.stderr)
    return 1 if results.missing else 0


if __name__ == "__main__":
    sys.exit(main())
