//! Linux Valgrind/Callgrind instruction-level benchmark suite (Layer 1).
//!
//! Uses `gungraun` (formerly `iai-callgrind`) to measure deterministic host CPU instructions,
//! cache metrics, and estimated cycles on GitHub Actions `ubuntu-latest` runners.
//!
//! All firmware loading, `SimMachine` / `MultiMachine` assembly, and resets execute in `setup`
//! so only the steady-state simulation loop is attributed to Callgrind counts.

#[cfg(target_os = "linux")]
#[path = "common/workloads.rs"]
mod workloads;

#[cfg(target_os = "linux")]
use std::hint::black_box;

#[cfg(target_os = "linux")]
use gungraun::{library_benchmark, library_benchmark_group, main};

#[cfg(target_os = "linux")]
use workloads::{PreparedWorkload, WorkloadId, execute_workload, prepare_workload};

#[cfg(target_os = "linux")]
fn setup_workload(id: WorkloadId) -> Result<PreparedWorkload, String> {
    prepare_workload(id)
}

#[cfg(target_os = "linux")]
fn run_prepared(
    prepared: Result<PreparedWorkload, String>,
) -> Result<(PreparedWorkload, u64), String> {
    let mut w = prepared?;
    let metrics = execute_workload(&mut w)?;
    Ok(black_box((w, metrics.insns)))
}

#[cfg(target_os = "linux")]
fn check_and_drop(outcome: Result<(PreparedWorkload, u64), String>) {
    if let Err(err) = outcome {
        eprintln!("ci_instr_bench workload failed: {err}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::steady_state(
    args = (WorkloadId::ArmCpuRtos),
    setup = setup_workload,
    teardown = check_and_drop
)]
fn bench_arm_cpu_rtos(
    prepared: Result<PreparedWorkload, String>,
) -> Result<(PreparedWorkload, u64), String> {
    run_prepared(prepared)
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::steady_state(
    args = (WorkloadId::ArmPeriphDisplay),
    setup = setup_workload,
    teardown = check_and_drop
)]
fn bench_arm_periph_display(
    prepared: Result<PreparedWorkload, String>,
) -> Result<(PreparedWorkload, u64), String> {
    run_prepared(prepared)
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::steady_state(
    args = (WorkloadId::RiscvIdf),
    setup = setup_workload,
    teardown = check_and_drop
)]
fn bench_riscv_idf(
    prepared: Result<PreparedWorkload, String>,
) -> Result<(PreparedWorkload, u64), String> {
    run_prepared(prepared)
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::steady_state(
    args = (WorkloadId::XtensaSmp),
    setup = setup_workload,
    teardown = check_and_drop
)]
fn bench_xtensa_smp(
    prepared: Result<PreparedWorkload, String>,
) -> Result<(PreparedWorkload, u64), String> {
    run_prepared(prepared)
}

#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::steady_state(
    args = (WorkloadId::MultiChip),
    setup = setup_workload,
    teardown = check_and_drop
)]
fn bench_multi_chip(
    prepared: Result<PreparedWorkload, String>,
) -> Result<(PreparedWorkload, u64), String> {
    run_prepared(prepared)
}

#[cfg(target_os = "linux")]
library_benchmark_group!(
    name = rsemu_workloads,
    benchmarks = [
        bench_arm_cpu_rtos,
        bench_arm_periph_display,
        bench_riscv_idf,
        bench_xtensa_smp,
        bench_multi_chip
    ]
);

#[cfg(target_os = "linux")]
main!(library_benchmark_groups = rsemu_workloads);

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("ci_instr_bench requires Linux + Valgrind (gungraun)");
}
