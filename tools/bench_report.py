#!/usr/bin/env python3
"""Aggregate rsemu performance benchmark results (Layers 1, 2 & 3) into a Markdown report.

Supports:
- Layer 2/3 JSON output from `perf_bench` (`--perf-current`, `--perf-baseline`).
- Layer 1 Gungraun `summary.json` files (`--gungraun-dir`).
- M3 repeatability check across multiple Gungraun runs (`--repeatability-dirs dir1 dir2 dir3`).
- Optional `--strict` exit code when regression thresholds are exceeded.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any


def unwrap_num(val: Any) -> float | None:
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, (int, float)):
        return float(val)
    if isinstance(val, dict):
        for key in ("Int", "Float", "new", "left"):
            if key in val:
                return unwrap_num(val[key])
    return None


def extract_pair(val: Any) -> tuple[float | None, float | None]:
    """Return `(new, old)` from a Gungraun metric entry."""
    if isinstance(val, dict):
        # Gungraun summary schema v7 wraps metric values under `{"values": {"new": ..., "old": ...}}`.
        if "values" in val and isinstance(val["values"], dict):
            return extract_pair(val["values"])
        if "left" in val or "right" in val:
            return unwrap_num(val.get("left")), unwrap_num(val.get("right"))
        if "new" in val or "old" in val:
            return unwrap_num(val.get("new")), unwrap_num(val.get("old"))
        if "metrics" in val and isinstance(val["metrics"], dict):
            return extract_pair(val["metrics"])
    return unwrap_num(val), None


def extract_metric_map(metrics: dict[str, Any]) -> dict[str, tuple[float | None, float | None]]:
    out: dict[str, tuple[float | None, float | None]] = {}
    for k, v in metrics.items():
        if isinstance(v, dict) and ("metrics" in v):
            continue
        new_v, old_v = extract_pair(v)
        if new_v is not None or old_v is not None:
            out[k] = (new_v, old_v)
    return out


def find_callgrind_metrics(node: Any) -> dict[str, tuple[float | None, float | None]] | None:
    """Locate the metric dict containing Callgrind `Ir` / `Instructions`."""
    if isinstance(node, dict):
        # Prefer Gungraun v7 explicit Callgrind profile -> data.total.metrics.
        profiles = node.get("profiles")
        if isinstance(profiles, list):
            for prof in profiles:
                if isinstance(prof, dict) and prof.get("tool") == "Callgrind":
                    data = prof.get("data")
                    if isinstance(data, dict):
                        total = data.get("total")
                        if isinstance(total, dict) and isinstance(total.get("metrics"), dict):
                            return extract_metric_map(total["metrics"])
        metrics = node.get("metrics")
        if isinstance(metrics, dict):
            # Gungraun v6/v7 stores either flat metrics (`Ir`, `Dr`, `EstimatedCycles`)
            # or tool-tagged metrics (`Left` / `Right` / `Callgrind`).
            if any(
                key in metrics
                for key in ("Ir", "Instructions", "EstimatedCycles", "L1hits", "LLhits")
            ):
                return extract_metric_map(metrics)
            if "Left" in metrics and isinstance(metrics["Left"], dict):
                found = find_callgrind_metrics({"metrics": metrics["Left"]})
                if found:
                    return found
        # Handle Gungraun v6/v7 summaries where tool metrics sit under `total.metrics`.
        for key in ("total", "summary", "summaries", "profiles", "callgrind"):
            if key in node:
                found = find_callgrind_metrics(node[key])
                if found:
                    return found
        for k, v in node.items():
            if k in ("total", "summary", "summaries", "profiles", "callgrind"):
                continue
            if isinstance(v, (dict, list)):
                found = find_callgrind_metrics(v)
                if found:
                    return found
    elif isinstance(node, list):
        for item in node:
            found = find_callgrind_metrics(item)
            if found:
                return found
    return None


def parse_gungraun_dir(root: Path) -> dict[str, dict[str, tuple[float | None, float | None]]]:
    results: dict[str, dict[str, tuple[float | None, float | None]]] = {}
    if not root.exists():
        return results
    for path in sorted(root.rglob("summary.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            print(f"WARNING: failed to parse {path}: {exc}", file=sys.stderr)
            continue
        name = (
            data.get("function_name")
            or data.get("id")
            or path.parent.name
        )
        # Disambiguate with benchmark id if present (e.g. `bench_arm_cpu_rtos.steady_state`).
        bench_id = data.get("id")
        if bench_id and bench_id not in name:
            label = f"{name}::{bench_id}"
        else:
            label = str(name)
        metrics = find_callgrind_metrics(data)
        if metrics:
            results[label] = metrics
    return results


def metric_by_aliases(
    metrics: dict[str, tuple[float | None, float | None]],
    aliases: tuple[str, ...],
) -> tuple[float | None, float | None]:
    for key in aliases:
        if key in metrics:
            return metrics[key]
    return None, None


def fmt_pct(new_v: float | None, old_v: float | None) -> tuple[str, float | None]:
    if new_v is None or old_v is None:
        return "—", None
    if old_v == 0:
        pct = 0.0 if new_v == 0 else 100.0
    else:
        pct = ((new_v - old_v) / old_v) * 100.0
    return f"{pct:+.3f}%", pct


def fmt_int(val: float | None) -> str:
    if val is None:
        return "—"
    return f"{int(round(val)):,}"


def pct_delta_u64(cur: int, base: int) -> float:
    if base == 0:
        return 0.0 if cur == 0 else 100.0
    return ((cur - base) / base) * 100.0


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate Markdown report for rsemu perf benchmarks.")
    parser.add_argument("--perf-current", type=Path, help="Path to current perf_bench JSON.")
    parser.add_argument("--perf-baseline", type=Path, help="Path to baseline perf_bench JSON.")
    parser.add_argument("--gungraun-dir", type=Path, help="Directory containing Gungraun summary.json files.")
    parser.add_argument(
        "--repeatability-dirs",
        nargs="+",
        type=Path,
        help="Multiple Gungraun output directories to verify Ir variance < 0.5%%.",
    )
    parser.add_argument("--markdown-out", type=Path, required=True, help="Output Markdown path.")
    parser.add_argument("--max-alloc-increase", type=int, default=0)
    parser.add_argument("--max-events-pct", type=float, default=5.0)
    parser.add_argument("--max-quanta-pct", type=float, default=5.0)
    parser.add_argument("--max-ir-warn-pct", type=float, default=2.0)
    parser.add_argument("--max-ir-alert-pct", type=float, default=5.0)
    parser.add_argument("--max-repeat-pct", type=float, default=0.5)
    parser.add_argument("--strict", action="store_true", help="Exit non-zero on alert violations.")
    args = parser.parse_args()

    lines: list[str] = ["<!-- rsemu-perf-bench -->", "## rsemu Performance Benchmark Report", ""]
    overall_alerts: list[str] = []
    overall_warns: list[str] = []

    # Layer 2 & 3: deterministic counters + relative ratio
    if args.perf_current and args.perf_current.exists():
        cur = json.loads(args.perf_current.read_text(encoding="utf-8"))
        base_map: dict[str, dict[str, Any]] = {}
        if args.perf_baseline and args.perf_baseline.exists():
            base = json.loads(args.perf_baseline.read_text(encoding="utf-8"))
            base_map = {w["id"]: w for w in base.get("workloads", [])}

        lines.append("### Layer 2 & 3 — Deterministic Counters & Normalized Ratio")
        lines.append("")
        lines.append(
            f"Reference kernel (`{cur.get('ref_kernel_iters', 0):,}` iters): "
            f"`{cur.get('ref_ns', 0) / 1e6:.3f} ms`"
        )
        lines.append("")
        lines.append(
            "| Status | Workload | Insns | Events | IRQs | Quanta | Alloc Calls | Alloc Bytes | Ratio | RT Factor |"
        )
        lines.append("| :---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
        for w in cur.get("workloads", []):
            wid = w["id"]
            b = base_map.get(wid)
            status = "🟢"
            ev_cell = f"{w['events_fired']:,}"
            q_cell = f"{w['quantum_count']:,}"
            alloc_cell = f"{w['alloc_calls']:,}"
            if b is not None:
                da = int(w["alloc_calls"]) - int(b["alloc_calls"])
                de = pct_delta_u64(int(w["events_fired"]), int(b["events_fired"]))
                dq = pct_delta_u64(int(w["quantum_count"]), int(b["quantum_count"]))
                alloc_cell = f"{w['alloc_calls']:,} ({da:+})"
                ev_cell = f"{w['events_fired']:,} ({de:+.2f}%)"
                q_cell = f"{w['quantum_count']:,} ({dq:+.2f}%)"
                if da > args.max_alloc_increase:
                    status = "🔴"
                    overall_alerts.append(
                        f"{wid}: alloc_calls regressed {b['alloc_calls']} → {w['alloc_calls']} ({da:+})"
                    )
                if de > args.max_events_pct:
                    status = "🔴"
                    overall_alerts.append(f"{wid}: events_fired {de:+.2f}% (> +{args.max_events_pct:.2f}%)")
                if dq > args.max_quanta_pct:
                    status = "🔴"
                    overall_alerts.append(f"{wid}: quantum_count {dq:+.2f}% (> +{args.max_quanta_pct:.2f}%)")
            lines.append(
                f"| {status} | `{wid}` | {w['insns']:,} | {ev_cell} | {w['interrupts_delivered']:,} "
                f"| {q_cell} | {alloc_cell} | {w['alloc_bytes']:,} "
                f"| {w['norm_ratio']:.3f} | {w['realtime_factor']:.2f}x |"
            )
        lines.append("")

    # Layer 1: Gungraun Valgrind / Callgrind instructions
    if args.gungraun_dir and args.gungraun_dir.exists():
        g_results = parse_gungraun_dir(args.gungraun_dir)
        lines.append("### Layer 1 — Valgrind Callgrind Instruction Counts (Gungraun)")
        lines.append("")
        if not g_results:
            lines.append("_No Gungraun `summary.json` files found._")
            lines.append("")
        else:
            lines.append(
                "| Status | Benchmark | Instructions (`Ir`) | `Ir` Δ | L1 Hits | LL Hits | Estimated Cycles | Cycles Δ |"
            )
            lines.append("| :---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |")
            for name, m in sorted(g_results.items()):
                ir_new, ir_old = metric_by_aliases(m, ("Ir", "Instructions"))
                l1_new, _ = metric_by_aliases(m, ("L1hits", "L1Hits"))
                ll_new, _ = metric_by_aliases(m, ("LLhits", "LLHits"))
                cyc_new, cyc_old = metric_by_aliases(
                    m, ("EstimatedCycles", "Estimated Cycles", "Cycles")
                )
                ir_delta_s, ir_delta = fmt_pct(ir_new, ir_old)
                cyc_delta_s, _ = fmt_pct(cyc_new, cyc_old)
                status = "🟢"
                if ir_delta is not None:
                    if ir_delta > args.max_ir_alert_pct:
                        status = "🔴"
                        overall_alerts.append(
                            f"{name}: Callgrind Ir {ir_delta:+.3f}% (> +{args.max_ir_alert_pct:.2f}%)"
                        )
                    elif ir_delta > args.max_ir_warn_pct:
                        status = "🟡"
                        overall_warns.append(
                            f"{name}: Callgrind Ir {ir_delta:+.3f}% (+{args.max_ir_warn_pct:.2f}% ~ +{args.max_ir_alert_pct:.2f}%)"
                        )
                lines.append(
                    f"| {status} | `{name}` | {fmt_int(ir_new)} | {ir_delta_s} "
                    f"| {fmt_int(l1_new)} | {fmt_int(ll_new)} | {fmt_int(cyc_new)} | {cyc_delta_s} |"
                )
            lines.append("")

    # M3 repeatability verification across N runs
    if args.repeatability_dirs:
        run_maps = [parse_gungraun_dir(d) for d in args.repeatability_dirs]
        all_names = sorted({k for rm in run_maps for k in rm})
        lines.append(f"### Repeatability Check ({len(args.repeatability_dirs)} consecutive Valgrind runs)")
        lines.append("")
        if not all_names:
            lines.append("_No Gungraun `summary.json` files found across repeatability directories._")
            lines.append("")
        else:
            run_hdr = " | ".join(f"Run {i + 1} `Ir`" for i in range(len(run_maps)))
            run_sep = " | ".join("---:" for _ in run_maps)
            lines.append(f"| Status | Benchmark | {run_hdr} | Spread % |")
            lines.append(f"| :---: | --- | {run_sep} | ---: |")
            for name in all_names:
                vals: list[float] = []
                cells: list[str] = []
                for rm in run_maps:
                    m = rm.get(name, {})
                    ir_new, _ = metric_by_aliases(m, ("Ir", "Instructions"))
                    cells.append(fmt_int(ir_new))
                    if ir_new is not None:
                        vals.append(ir_new)
                if len(vals) >= 2 and min(vals) > 0:
                    spread_pct = ((max(vals) - min(vals)) / min(vals)) * 100.0
                    status = "🟢" if spread_pct < args.max_repeat_pct else "🔴"
                    if spread_pct >= args.max_repeat_pct:
                        overall_alerts.append(
                            f"{name}: repeatability spread {spread_pct:.4f}% (>= {args.max_repeat_pct:.2f}%)"
                        )
                    spread_s = f"{spread_pct:.4f}%"
                else:
                    status = "🟡"
                    spread_s = "—"
                lines.append(f"| {status} | `{name}` | {' | '.join(cells)} | {spread_s} |")
            lines.append("")

    # Threshold summary
    if overall_alerts:
        lines.append("### Gate Verdict: 🔴 Alert (soft warning mode unless `--strict`)")
        for msg in overall_alerts:
            lines.append(f"- 🔴 {msg}")
    elif overall_warns:
        lines.append("### Gate Verdict: 🟡 Warning")
        for msg in overall_warns:
            lines.append(f"- 🟡 {msg}")
    else:
        lines.append("### Gate Verdict: 🟢 Pass")
        lines.append(
            f"- Thresholds: `Ir` warn > `+{args.max_ir_warn_pct:.1f}%`, alert > `+{args.max_ir_alert_pct:.1f}%`; "
            f"`alloc_calls` > `+{args.max_alloc_increase}`; `events`/`quanta` > `+{args.max_events_pct:.1f}%`."
        )
    lines.append("")

    args.markdown_out.parent.mkdir(parents=True, exist_ok=True)
    args.markdown_out.write_text("\n".join(lines), encoding="utf-8")

    if overall_alerts and args.strict:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
