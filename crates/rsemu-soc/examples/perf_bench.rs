//! Deterministic performance benchmark runner for `rsemu-soc` (Layers 2 & 3).
//!
//! Measures steady-state simulation execution across the standardized workload suite:
//! - Layer 2 (0% variance, CI gate): `insns`, `events_fired`, `interrupts_delivered`,
//!   `quantum_count`, `alloc_calls`, and `alloc_bytes`.
//! - Layer 3 (local tuning aid): wall-clock time normalized against an internal pure-Rust
//!   integer loop (`norm_ratio = sim_wall_ns / ref_ns`) and `realtime_factor`.

#[path = "../benches/common/workloads.rs"]
mod workloads;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use workloads::{WorkloadId, execute_workload, prepare_workload, verify_workload};

static COUNTING_ENABLED: AtomicBool = AtomicBool::new(false);
static ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

/// Scoped counting wrapper around the system allocator (bench binary only).
struct CountingAlloc;

#[global_allocator]
static GLOBAL_ALLOC: CountingAlloc = CountingAlloc;

// SAFETY: Every allocation and deallocation forwards verbatim to `std::alloc::System`
// with the exact same `Layout` and pointer invariants. The atomic counters are lock-free
// and never allocate.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::alloc` layout contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` layout contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING_ENABLED.load(Ordering::Relaxed) {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        }
        // SAFETY: Caller upholds `GlobalAlloc::realloc` pointer and layout contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` pointer and layout contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn with_alloc_counting<T, F: FnOnce() -> T>(f: F) -> (T, u64, u64) {
    ALLOC_CALLS.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    COUNTING_ENABLED.store(true, Ordering::SeqCst);
    fence(Ordering::SeqCst);

    let out = f();

    fence(Ordering::SeqCst);
    COUNTING_ENABLED.store(false, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    let calls = ALLOC_CALLS.load(Ordering::SeqCst);
    let bytes = ALLOC_BYTES.load(Ordering::SeqCst);
    (out, calls, bytes)
}

const REF_LOOP_ITERS: u64 = 20_000_000;

fn run_reference_kernel(iters: u64) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..iters {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        hash ^= x;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    black_box(hash)
}

fn measure_reference_ns() -> u64 {
    let _ = run_reference_kernel(REF_LOOP_ITERS / 10);
    let mut samples = [0u64; 3];
    for slot in &mut samples {
        let start = Instant::now();
        let _ = run_reference_kernel(black_box(REF_LOOP_ITERS));
        *slot = start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
    }
    samples.sort_unstable();
    samples[1].max(1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BenchReport {
    schema_version: u32,
    ref_kernel_iters: u64,
    ref_ns: u64,
    workloads: Vec<WorkloadReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkloadReport {
    id: String,
    description: String,
    insns: u64,
    sim_time_ps: u64,
    events_fired: u64,
    interrupts_delivered: u64,
    quantum_count: u64,
    alloc_calls: u64,
    alloc_bytes: u64,
    stop_reason: String,
    wall_ns: u64,
    norm_ratio: f64,
    mips: f64,
    realtime_factor: f64,
}

struct CliArgs {
    filter: Option<String>,
    runs: usize,
    json_out: Option<PathBuf>,
    compare: Option<PathBuf>,
    check_gate: Option<PathBuf>,
    markdown_out: Option<PathBuf>,
    max_alloc_increase: u64,
    max_events_pct: f64,
    max_quanta_pct: f64,
    strict: bool,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut it = env::args().skip(1);
    let mut filter = None;
    let mut runs = 1usize;
    let mut json_out = None;
    let mut compare = None;
    let mut check_gate = None;
    let mut markdown_out = None;
    let mut max_alloc_increase = 0u64;
    let mut max_events_pct = 5.0f64;
    let mut max_quanta_pct = 5.0f64;
    let mut strict = false;

    while let Some(flag) = it.next() {
        let mut next = || {
            it.next()
                .ok_or_else(|| format!("missing value after '{flag}'"))
        };
        match flag.as_str() {
            "--filter" => filter = Some(next()?),
            "--runs" => {
                runs = next()?
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --runs: {e}"))?
                    .max(1);
            }
            "--json" => json_out = Some(PathBuf::from(next()?)),
            "--compare" => compare = Some(PathBuf::from(next()?)),
            "--check-gate" => check_gate = Some(PathBuf::from(next()?)),
            "--markdown" => markdown_out = Some(PathBuf::from(next()?)),
            "--max-alloc-increase" => {
                max_alloc_increase = next()?
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --max-alloc-increase: {e}"))?;
            }
            "--max-events-pct" => {
                max_events_pct = next()?
                    .parse::<f64>()
                    .map_err(|e| format!("invalid --max-events-pct: {e}"))?;
            }
            "--max-quanta-pct" => {
                max_quanta_pct = next()?
                    .parse::<f64>()
                    .map_err(|e| format!("invalid --max-quanta-pct: {e}"))?;
            }
            "--strict" => strict = true,
            "--help" | "-h" => {
                println!(
                    "Usage: perf_bench [OPTIONS]\n\
                     Options:\n  \
                       --filter <substr>            Run only workloads whose id contains <substr>\n  \
                       --runs <N>                   Repeat each workload N times (default: 1)\n  \
                       --json <path>                Write structured JSON report\n  \
                       --compare <baseline.json>    Print comparison table vs baseline\n  \
                       --check-gate <baseline.json> Evaluate Layer 2 deterministic thresholds\n  \
                       --markdown <path>            Write Markdown summary table\n  \
                       --max-alloc-increase <u64>   Allowed alloc_calls increase (default: 0)\n  \
                       --max-events-pct <f64>       Allowed events_fired increase % (default: 5.0)\n  \
                       --max-quanta-pct <f64>       Allowed quantum_count increase % (default: 5.0)\n  \
                       --strict                     Exit non-zero on gate violation"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    Ok(CliArgs {
        filter,
        runs,
        json_out,
        compare,
        check_gate,
        markdown_out,
        max_alloc_increase,
        max_events_pct,
        max_quanta_pct,
        strict,
    })
}

fn load_report(path: &PathBuf) -> Result<BenchReport, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read baseline '{}': {e}", path.display()))?;
    serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse baseline '{}': {e}", path.display()))
}

fn pct_delta(cur: u64, base: u64) -> f64 {
    if base == 0 {
        if cur == 0 { 0.0 } else { 100.0 }
    } else {
        ((cur as f64 - base as f64) / base as f64) * 100.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeterministicSnapshot {
    insns: u64,
    sim_time_ps: u64,
    events_fired: u64,
    interrupts_delivered: u64,
    quantum_count: u64,
    alloc_calls: u64,
    alloc_bytes: u64,
    stop_reason: String,
}

fn run_single_workload(id: WorkloadId, runs: usize, ref_ns: u64) -> Result<WorkloadReport, String> {
    let mut wall_samples = Vec::with_capacity(runs);
    let mut baseline_det: Option<DeterministicSnapshot> = None;

    for run_idx in 0..runs {
        let mut prepared = prepare_workload(id)?;
        let start = Instant::now();
        let (result, alloc_calls, alloc_bytes) =
            with_alloc_counting(|| execute_workload(&mut prepared));
        let wall_ns = start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        let metrics = result?;
        verify_workload(&prepared)?;
        drop(prepared);

        let det = DeterministicSnapshot {
            insns: metrics.insns,
            sim_time_ps: metrics.sim_time_ps,
            events_fired: metrics.events_fired,
            interrupts_delivered: metrics.interrupts_delivered,
            quantum_count: metrics.quantum_count,
            alloc_calls,
            alloc_bytes,
            stop_reason: metrics.stop_reason,
        };
        if let Some(prev) = &baseline_det {
            if *prev != det {
                return Err(format!(
                    "nondeterminism detected in '{}' on run {}: prev={prev:?} vs cur={det:?}",
                    id.as_str(),
                    run_idx + 1
                ));
            }
        } else {
            baseline_det = Some(det);
        }
        wall_samples.push(wall_ns);
    }

    wall_samples.sort_unstable();
    let wall_ns = wall_samples[wall_samples.len() / 2].max(1);
    let snap = baseline_det.ok_or_else(|| "no workload runs executed".to_string())?;

    let norm_ratio = wall_ns as f64 / ref_ns as f64;
    let mips = (snap.insns as f64) / (wall_ns as f64 / 1e9) / 1e6;
    let realtime_factor = (snap.sim_time_ps as f64 / 1000.0) / wall_ns as f64;

    Ok(WorkloadReport {
        id: id.as_str().to_string(),
        description: id.description().to_string(),
        insns: snap.insns,
        sim_time_ps: snap.sim_time_ps,
        events_fired: snap.events_fired,
        interrupts_delivered: snap.interrupts_delivered,
        quantum_count: snap.quantum_count,
        alloc_calls: snap.alloc_calls,
        alloc_bytes: snap.alloc_bytes,
        stop_reason: snap.stop_reason,
        wall_ns,
        norm_ratio,
        mips,
        realtime_factor,
    })
}

fn print_summary_table(report: &BenchReport) {
    println!(
        "Reference kernel ({} iters): {:.3} ms",
        report.ref_kernel_iters,
        report.ref_ns as f64 / 1e6
    );
    println!(
        "{:<25} {:>10} {:>8} {:>7} {:>7} {:>10} {:>11} {:>8} {:>8}",
        "WORKLOAD", "INSNS", "EVENTS", "IRQS", "QUANTA", "ALLOCS", "ALLOC_B", "RATIO", "MIPS"
    );
    println!("{}", "-".repeat(104));
    for w in &report.workloads {
        println!(
            "{:<25} {:>10} {:>8} {:>7} {:>7} {:>10} {:>11} {:>8.3} {:>8.2}",
            w.id,
            w.insns,
            w.events_fired,
            w.interrupts_delivered,
            w.quantum_count,
            w.alloc_calls,
            w.alloc_bytes,
            w.norm_ratio,
            w.mips
        );
    }
}

fn print_compare_table(current: &BenchReport, baseline: &BenchReport) {
    let base_map: BTreeMap<&str, &WorkloadReport> = baseline
        .workloads
        .iter()
        .map(|w| (w.id.as_str(), w))
        .collect();
    println!("\n=== Comparison vs Baseline ===");
    println!(
        "{:<25} {:>14} {:>14} {:>14} {:>14} {:>12}",
        "WORKLOAD", "INSNS Δ", "EVENTS Δ", "QUANTA Δ", "ALLOCS Δ", "RATIO Δ"
    );
    println!("{}", "-".repeat(98));
    for w in &current.workloads {
        if let Some(b) = base_map.get(w.id.as_str()) {
            let ratio_pct = if b.norm_ratio > 0.0 {
                ((w.norm_ratio - b.norm_ratio) / b.norm_ratio) * 100.0
            } else {
                0.0
            };
            println!(
                "{:<25} {:>+13.2}% {:>+13.2}% {:>+13.2}% {:>+14} {:>+11.2}%",
                w.id,
                pct_delta(w.insns, b.insns),
                pct_delta(w.events_fired, b.events_fired),
                pct_delta(w.quantum_count, b.quantum_count),
                w.alloc_calls as i128 - b.alloc_calls as i128,
                ratio_pct
            );
        } else {
            println!("{:<25} {:>14}", w.id, "(new)");
        }
    }
}

fn render_markdown(current: &BenchReport, baseline: Option<&BenchReport>) -> String {
    let base_map: BTreeMap<&str, &WorkloadReport> = baseline
        .map(|b| {
            b.workloads
                .iter()
                .map(|w| (w.id.as_str(), w))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();

    let mut md = String::new();
    md.push_str("| Workload | Insns | Events | IRQs | Quanta | Alloc Calls | Alloc Bytes | Ratio | RT Factor |\n");
    md.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for w in &current.workloads {
        let (alloc_cell, ev_cell, q_cell) = if let Some(b) = base_map.get(w.id.as_str()) {
            let da = w.alloc_calls as i128 - b.alloc_calls as i128;
            let de = pct_delta(w.events_fired, b.events_fired);
            let dq = pct_delta(w.quantum_count, b.quantum_count);
            (
                format!("{} ({da:+})", w.alloc_calls),
                format!("{} ({de:+.2}%)", w.events_fired),
                format!("{} ({dq:+.2}%)", w.quantum_count),
            )
        } else {
            (
                w.alloc_calls.to_string(),
                w.events_fired.to_string(),
                w.quantum_count.to_string(),
            )
        };
        md.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} | {} | {:.3} | {:.2}x |\n",
            w.id,
            w.insns,
            ev_cell,
            w.interrupts_delivered,
            q_cell,
            alloc_cell,
            w.alloc_bytes,
            w.norm_ratio,
            w.realtime_factor
        ));
    }
    md
}

fn evaluate_gate(
    current: &BenchReport,
    baseline: &BenchReport,
    max_alloc_increase: u64,
    max_events_pct: f64,
    max_quanta_pct: f64,
) -> Vec<String> {
    let base_map: BTreeMap<&str, &WorkloadReport> = baseline
        .workloads
        .iter()
        .map(|w| (w.id.as_str(), w))
        .collect();
    let mut violations = Vec::new();
    for w in &current.workloads {
        let Some(b) = base_map.get(w.id.as_str()) else {
            continue;
        };
        if w.alloc_calls > b.alloc_calls.saturating_add(max_alloc_increase) {
            violations.push(format!(
                "{}: alloc_calls regressed {} -> {} (allowed +{max_alloc_increase})",
                w.id, b.alloc_calls, w.alloc_calls
            ));
        }
        let ev_pct = pct_delta(w.events_fired, b.events_fired);
        if ev_pct > max_events_pct {
            violations.push(format!(
                "{}: events_fired regressed {} -> {} ({ev_pct:+.2}% > +{max_events_pct:.2}%)",
                w.id, b.events_fired, w.events_fired
            ));
        }
        let q_pct = pct_delta(w.quantum_count, b.quantum_count);
        if q_pct > max_quanta_pct {
            violations.push(format!(
                "{}: quantum_count regressed {} -> {} ({q_pct:+.2}% > +{max_quanta_pct:.2}%)",
                w.id, b.quantum_count, w.quantum_count
            ));
        }
    }
    violations
}

fn main() -> Result<(), String> {
    let args = parse_args()?;
    let ref_ns = measure_reference_ns();

    let mut workloads = Vec::new();
    for &id in WorkloadId::ALL {
        if let Some(f) = &args.filter
            && !id.as_str().contains(f.as_str())
        {
            continue;
        }
        workloads.push(run_single_workload(id, args.runs, ref_ns)?);
    }

    if workloads.is_empty() {
        return Err("no workloads matched --filter".to_string());
    }

    let report = BenchReport {
        schema_version: 1,
        ref_kernel_iters: REF_LOOP_ITERS,
        ref_ns,
        workloads,
    };

    print_summary_table(&report);

    if let Some(path) = &args.json_out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create dir '{}': {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("failed to serialize JSON report: {e}"))?;
        fs::write(path, format!("{json}\n"))
            .map_err(|e| format!("failed to write '{}': {e}", path.display()))?;
    }

    let baseline_for_compare = if let Some(p) = &args.compare {
        Some(load_report(p)?)
    } else {
        None
    };
    if let Some(b) = &baseline_for_compare {
        print_compare_table(&report, b);
    }

    let gate_baseline = if let Some(p) = &args.check_gate {
        if args.compare.as_ref() == Some(p) {
            baseline_for_compare.clone()
        } else {
            Some(load_report(p)?)
        }
    } else {
        None
    };

    if let Some(md_path) = &args.markdown_out {
        if let Some(parent) = md_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create dir '{}': {e}", parent.display()))?;
        }
        let md = render_markdown(
            &report,
            baseline_for_compare.as_ref().or(gate_baseline.as_ref()),
        );
        fs::write(md_path, md)
            .map_err(|e| format!("failed to write '{}': {e}", md_path.display()))?;
    }

    if let Some(b) = &gate_baseline {
        let violations = evaluate_gate(
            &report,
            b,
            args.max_alloc_increase,
            args.max_events_pct,
            args.max_quanta_pct,
        );
        if violations.is_empty() {
            println!("\nDeterministic gate: PASS");
        } else {
            println!(
                "\nDeterministic gate: WARNING ({} violation(s))",
                violations.len()
            );
            for v in &violations {
                println!("  - {v}");
            }
            if args.strict {
                return Err(format!(
                    "deterministic gate failed with {} violation(s)",
                    violations.len()
                ));
            }
        }
    }

    Ok(())
}
