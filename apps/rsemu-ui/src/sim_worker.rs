//! Dedicated background simulation worker thread so CPU emulation never blocks the 60 fps UI.
//!
//! Ownership handoff model:
//! - While paused, `SimHost` owns `SimMachine` directly (zero lock overhead for SVD/Hex/Disasm).
//! - While running, `SimHost` hands `SimMachine` to `SimWorker`, which executes instructions in
//!   batches on a background thread, drains virtual-time GPIO pulses (e.g. KY-040 encoder edges)
//!   with 0 ms UI latency, and publishes snapshots into an `Arc<Mutex<WorkerSnapshot>>`.
//! - On pause/stop/reset, `SimWorker::stop()` joins the thread and hands `SimMachine` right back.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rsemu_core::{SimMachine, StopReason};
use rsemu_soc::BoardHandles;

use crate::sim_host::{ArchKind, SpeedMode};

/// One virtual-time GPIO transition scheduled by the UI (e.g. KY-040 CLK/DT/SW edge).
#[derive(Debug, Clone)]
pub struct TimedGpioPulse {
    /// Delay relative to the previous pulse (or current virtual time) in milliseconds.
    pub delay_ms: u64,
    pub port: String,
    pub pin: u8,
    pub high: bool,
}

/// Commands sent from the UI thread to the background simulation thread (non-blocking).
#[derive(Debug)]
pub enum WorkerCmd {
    Stop,
    SetSpeed(SpeedMode),
    SetMmioTrace(bool),
    EnqueuePulses(Vec<TimedGpioPulse>),
}

/// Lightweight telemetry snapshot published by the worker at ~60 Hz.
#[derive(Debug, Clone, Default)]
pub struct WorkerSnapshot {
    pub pc: u32,
    pub sp: u32,
    pub reg_values: Vec<u32>,
    pub total_insns: u64,
    pub virtual_time_us: u64,
    pub cpu_hz: u64,
    pub stop_label: String,
    pub fault_msg: Option<String>,
    pub halted: bool,
    pub rev: u64,
}

struct ScheduledPulse {
    at_ps: u64,
    port: String,
    pin: u8,
    high: bool,
}

/// Running background simulation worker holding `SimMachine` until stopped.
pub struct SimWorker {
    cmd_tx: Sender<WorkerCmd>,
    stop_flag: Arc<AtomicBool>,
    snapshot: Arc<Mutex<WorkerSnapshot>>,
    handle: Option<JoinHandle<SimMachine>>,
}

impl SimWorker {
    /// Spawns the background simulation thread taking ownership of `machine`.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        mut machine: SimMachine,
        handles: Arc<BoardHandles>,
        pin_levels: Arc<Mutex<HashMap<String, bool>>>,
        pin_edges: Arc<Mutex<VecDeque<(String, bool)>>>,
        arch: ArchKind,
        breakpoints: Vec<u32>,
        mut speed: SpeedMode,
        mmio_trace: bool,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop_flag);
        let snapshot = Arc::new(Mutex::new(WorkerSnapshot {
            stop_label: "RUNNING".to_string(),
            ..WorkerSnapshot::default()
        }));
        let snap_worker = Arc::clone(&snapshot);

        machine.address_space_mut().enable_mmio_trace(mmio_trace);

        let handle = thread::spawn(move || {
            let mut pulses: VecDeque<ScheduledPulse> = VecDeque::new();
            let mut last_publish = Instant::now() - Duration::from_millis(20);
            let mut pace_wall = Instant::now();
            let mut pace_virt_ps = machine.now_ps();
            let mut rev = 0u64;

            while !stop_worker.load(Ordering::Relaxed) {
                if drain_commands(&cmd_rx, &mut machine, &mut speed, &mut pulses) {
                    break;
                }

                // Drain any GPIO pulses whose virtual timestamp is due.
                let now_ps = machine.now_ps();
                while pulses.front().is_some_and(|p| p.at_ps <= now_ps) {
                    if let Some(p) = pulses.pop_front() {
                        drive_pin(&handles, &pin_levels, &pin_edges, &p.port, p.pin, p.high);
                    }
                }

                // Choose batch size: fine-grained when breakpoints or pending pulses are active,
                // large and fast otherwise so Unicorn JIT & Interp run at peak throughput.
                let batch = if !breakpoints.is_empty() {
                    2_000
                } else if !pulses.is_empty() {
                    40_000
                } else {
                    match speed {
                        SpeedMode::Slow => 50_000,
                        SpeedMode::RealTime => 250_000,
                        SpeedMode::Fast => 500_000,
                        SpeedMode::Max => 1_000_000,
                    }
                };

                match machine.run_insns_with_reason(batch) {
                    Ok((_, reason)) => {
                        let pc = (machine.pc() as u32) & !1;
                        if breakpoints.contains(&pc) {
                            publish(
                                &snap_worker,
                                &machine,
                                arch,
                                "BREAKPOINT",
                                None,
                                true,
                                &mut rev,
                            );
                            break;
                        }
                        match reason {
                            StopReason::Fault(msg) => {
                                publish(
                                    &snap_worker,
                                    &machine,
                                    arch,
                                    "FAULT",
                                    Some(msg),
                                    true,
                                    &mut rev,
                                );
                                break;
                            }
                            StopReason::Halted => {
                                publish(
                                    &snap_worker,
                                    &machine,
                                    arch,
                                    "HALTED",
                                    None,
                                    true,
                                    &mut rev,
                                );
                                break;
                            }
                            StopReason::Wfi => {
                                publish(&snap_worker, &machine, arch, "WFI", None, true, &mut rev);
                                break;
                            }
                            StopReason::BudgetReached | StopReason::MmioStop => {}
                        }
                    }
                    Err(err) => {
                        publish(
                            &snap_worker,
                            &machine,
                            arch,
                            "ERROR",
                            Some(err),
                            true,
                            &mut rev,
                        );
                        break;
                    }
                }

                // Publish telemetry snapshot at ~60 Hz so the UI thread never stalls.
                if last_publish.elapsed() >= Duration::from_millis(16) {
                    publish(
                        &snap_worker,
                        &machine,
                        arch,
                        "RUNNING",
                        None,
                        false,
                        &mut rev,
                    );
                    last_publish = Instant::now();
                }

                // Gentle virtual-time pacing for Slow / RealTime / Fast (Max runs flat-out).
                let target_scale = match speed {
                    SpeedMode::Slow => Some(0.25_f64),
                    SpeedMode::RealTime => Some(1.0_f64),
                    SpeedMode::Fast => Some(4.0_f64),
                    SpeedMode::Max => None,
                };
                if let Some(scale) = target_scale {
                    let virt_dt_us = machine.now_ps().saturating_sub(pace_virt_ps) / 1_000_000;
                    let target_wall_us = (virt_dt_us as f64 / scale) as u64;
                    let elapsed_us = pace_wall.elapsed().as_micros() as u64;
                    if target_wall_us > elapsed_us + 2_000 {
                        let sleep_us = (target_wall_us - elapsed_us).min(12_000);
                        thread::sleep(Duration::from_micros(sleep_us));
                    }
                    if elapsed_us > 100_000 {
                        pace_wall = Instant::now();
                        pace_virt_ps = machine.now_ps();
                    }
                }
            }

            machine
        });

        Self {
            cmd_tx,
            stop_flag,
            snapshot,
            handle: Some(handle),
        }
    }

    pub fn send(&self, cmd: WorkerCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn latest_snapshot(&self) -> Option<WorkerSnapshot> {
        self.snapshot.lock().ok().map(|s| s.clone())
    }

    /// Stops the worker thread and returns the owned `SimMachine`.
    pub fn stop(mut self) -> Option<SimMachine> {
        self.stop_flag.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(WorkerCmd::Stop);
        self.handle.take().and_then(|h| h.join().ok())
    }
}

fn drain_commands(
    cmd_rx: &Receiver<WorkerCmd>,
    machine: &mut SimMachine,
    speed: &mut SpeedMode,
    pulses: &mut VecDeque<ScheduledPulse>,
) -> bool {
    while let Ok(cmd) = cmd_rx.try_recv() {
        match cmd {
            WorkerCmd::Stop => return true,
            WorkerCmd::SetSpeed(next) => *speed = next,
            WorkerCmd::SetMmioTrace(en) => {
                machine.address_space_mut().enable_mmio_trace(en);
            }
            WorkerCmd::EnqueuePulses(batch) => {
                let mut cursor_ps = pulses.back().map_or_else(|| machine.now_ps(), |p| p.at_ps);
                for item in batch {
                    cursor_ps =
                        cursor_ps.saturating_add(item.delay_ms.saturating_mul(1_000_000_000));
                    pulses.push_back(ScheduledPulse {
                        at_ps: cursor_ps,
                        port: item.port,
                        pin: item.pin,
                        high: item.high,
                    });
                }
            }
        }
    }
    false
}

fn drive_pin(
    handles: &BoardHandles,
    pin_levels: &Arc<Mutex<HashMap<String, bool>>>,
    pin_edges: &Arc<Mutex<VecDeque<(String, bool)>>>,
    port: &str,
    pin: u8,
    high: bool,
) {
    if let Some(h) = handles.stm32_gpio_inputs.get(port) {
        h.set_pin(pin, high);
    }
    if let Some(h) = handles.esp32_gpio_inputs.get(port) {
        h.set_pin(pin, high);
    }
    let label = if port == "GPIO" {
        format!("GPIO{pin}")
    } else if let Some(ch) = port.strip_prefix("GPIO").and_then(|s| s.chars().next()) {
        format!("P{ch}{pin}")
    } else {
        format!("GPIO{pin}")
    };
    if let Ok(mut map) = pin_levels.lock() {
        map.insert(label.clone(), high);
    }
    if let Ok(mut q) = pin_edges.lock() {
        q.push_back((label, high));
        if q.len() > 256 {
            q.pop_front();
        }
    }
}

fn publish(
    slot: &Arc<Mutex<WorkerSnapshot>>,
    machine: &SimMachine,
    arch: ArchKind,
    stop_label: &str,
    fault_msg: Option<String>,
    halted: bool,
    rev: &mut u64,
) {
    *rev = rev.wrapping_add(1);
    let pc = machine.pc() as u32;
    let sp = machine.sp() as u32;
    let reg_ids: &[u32] = match arch {
        ArchKind::Riscv32 => &[
            u32::MAX,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            9,
            10,
            11,
            12,
            13,
            14,
            15,
            16,
            17,
        ],
        ArchKind::Xtensa => &[
            u32::MAX,
            1,
            0,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            9,
            10,
            11,
            12,
            13,
            14,
            15,
        ],
        ArchKind::ArmM => &[u32::MAX, 13, 14, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
    };
    let reg_values: Vec<u32> = reg_ids
        .iter()
        .enumerate()
        .map(|(i, &id)| {
            if id == u32::MAX {
                pc
            } else if (i == 1 && matches!(arch, ArchKind::ArmM | ArchKind::Xtensa))
                || (arch == ArchKind::Riscv32 && id == 2)
            {
                sp
            } else {
                machine.read_reg(id).unwrap_or(0) as u32
            }
        })
        .collect();

    if let Ok(mut s) = slot.lock() {
        s.pc = pc;
        s.sp = sp;
        s.reg_values = reg_values;
        s.total_insns = machine.total_insns();
        s.virtual_time_us = machine.now_ps() / 1_000_000;
        s.cpu_hz = machine.clocks().hz("cpu");
        s.stop_label = stop_label.to_string();
        s.fault_msg = fault_msg;
        s.halted = halted;
        s.rev = *rev;
    }
}
