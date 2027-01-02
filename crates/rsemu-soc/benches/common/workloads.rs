//! Shared deterministic benchmark workload suite for `perf_bench` and `ci_instr_bench`.
//!
//! All paths are resolved relative to the workspace root (derived from `CARGO_MANIFEST_DIR`)
//! so benchmarks remain CWD-independent when invoked by `gungraun-runner` or other harnesses.

use std::path::{Path, PathBuf};

use rsemu_core::{FirmwareLoader, I2cSlave, SimMachine, SimTimePs, ms_to_ps};
use rsemu_peripherals::{
    LoopbackSpi, PinMapping, SharedDevice, Ssd1306I2c, St7789, VirtualUart, VirtualUartHandle,
};
use rsemu_soc::schema::parse_u64_addr;
use rsemu_soc::{
    AssembledTopology, BoardDevices, CpuEngine, SocArchConfig, SocBuilder, TopologyBuilder,
};

/// Identifiers for the standardized fixed benchmark workloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadId {
    ArmCpuRtos,
    ArmPeriphDisplay,
    RiscvIdf,
    XtensaSmp,
    MultiChip,
}

impl WorkloadId {
    /// Returns all benchmark workloads in canonical order.
    #[allow(dead_code)]
    pub const ALL: &'static [WorkloadId] = &[
        WorkloadId::ArmCpuRtos,
        WorkloadId::ArmPeriphDisplay,
        WorkloadId::RiscvIdf,
        WorkloadId::XtensaSmp,
        WorkloadId::MultiChip,
    ];

    /// Stable string identifier used in JSON baselines and CLI filters.
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            WorkloadId::ArmCpuRtos => "bench_arm_cpu_rtos",
            WorkloadId::ArmPeriphDisplay => "bench_arm_periph_display",
            WorkloadId::RiscvIdf => "bench_riscv_idf",
            WorkloadId::XtensaSmp => "bench_xtensa_smp",
            WorkloadId::MultiChip => "bench_multi_chip",
        }
    }

    /// Short description of the architecture and hot paths exercised.
    #[allow(dead_code)]
    pub const fn description(self) -> &'static str {
        match self {
            WorkloadId::ArmCpuRtos => "STM32F407VG (Cortex-M4F) RTOS PendSV + FPU (50ms sim)",
            WorkloadId::ArmPeriphDisplay => {
                "STM32F407VG (Cortex-M4F) ST7789 SPI + SSD1306 I2C + I2C2 read (50ms sim)"
            }
            WorkloadId::RiscvIdf => "ESP32-C3 (RV32IMC) ESP-IDF FreeRTOS + Flash Cache (200ms sim)",
            WorkloadId::XtensaSmp => "ESP32-S3 (Xtensa LX7 SMP) dual-core scheduling (2M cap)",
            WorkloadId::MultiChip => {
                "STM32F407VG + ESP32-C3 MultiMachine UART/GPIO topology (5ms sim)"
            }
        }
    }
}

/// Execution budget mode for a single-chip workload.
#[derive(Debug, Clone, Copy)]
pub enum RunMode {
    ForPs(SimTimePs),
    MaxInsns(u64),
}

/// Allocation-free I2C slave returning a fixed read sequence without recording writes.
struct ConstSeqI2cSlave {
    addr7: u8,
    seq: &'static [u8],
    cursor: usize,
}

impl ConstSeqI2cSlave {
    const fn new(addr7: u8, seq: &'static [u8]) -> Self {
        Self {
            addr7,
            seq,
            cursor: 0,
        }
    }
}

impl I2cSlave for ConstSeqI2cSlave {
    fn address(&mut self, addr7: u8, _read: bool) -> bool {
        addr7 == self.addr7
    }

    fn write_byte(&mut self, _data: u8) {}

    fn read_byte(&mut self) -> u8 {
        if self.cursor < self.seq.len() {
            let b = self.seq[self.cursor];
            self.cursor += 1;
            b
        } else {
            0xFF
        }
    }

    fn stop(&mut self) {}

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

/// Fully constructed, reset workload ready for steady-state execution.
pub enum PreparedWorkload {
    Single {
        machine: Box<SimMachine>,
        uart: VirtualUartHandle,
        run_mode: RunMode,
        expect_uart: &'static str,
    },
    Multi {
        assembled: Box<AssembledTopology>,
        duration_ps: SimTimePs,
    },
}

/// Deterministic counters returned from running a prepared workload.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct WorkloadMetrics {
    pub insns: u64,
    pub sim_time_ps: u64,
    pub events_fired: u64,
    pub interrupts_delivered: u64,
    pub quantum_count: u64,
    pub stop_reason: String,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn resolve_soc_json(root: &Path, soc_rel: &str) -> PathBuf {
    root.join("configs/soc").join(soc_rel)
}

fn load_svd_xml(root: &Path, svd_file: Option<&str>) -> Option<String> {
    let file = svd_file?;
    std::fs::read_to_string(root.join("configs/svd").join(file)).ok()
}

fn resolve_soc_path_under(root: &Path, soc: &str) -> Result<PathBuf, String> {
    let direct = Path::new(soc);
    if direct.is_absolute() && direct.exists() {
        return Ok(direct.to_path_buf());
    }
    let rel = root.join(soc);
    if rel.exists() {
        return Ok(rel);
    }
    let stem = soc.trim_end_matches(".json");
    let soc_root = root.join("configs/soc");
    for sub in ["esp32", "stm32f1", "stm32f4", "stm32g4", ""] {
        let candidate = if sub.is_empty() {
            soc_root.join(format!("{stem}.json"))
        } else {
            soc_root.join(sub).join(format!("{stem}.json"))
        };
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "SoC manifest '{soc}' not found under '{}'",
        soc_root.display()
    ))
}

struct SingleSpec {
    soc_rel: &'static str,
    fw_rel: &'static str,
    uart_name: &'static str,
    uart_rx: &'static [u8],
    run_mode: RunMode,
    expect_uart: &'static str,
}

fn build_single(
    spec: SingleSpec,
    configure_devices: impl FnOnce(&mut BoardDevices),
    configure_handles: impl FnOnce(&rsemu_soc::BoardHandles),
) -> Result<PreparedWorkload, String> {
    let root = workspace_root();
    let soc_path = resolve_soc_json(&root, spec.soc_rel);
    let config = SocBuilder::load_config(&soc_path)?;
    let svd_xml = load_svd_xml(&root, config.svd_file.as_deref());

    let mut devices = BoardDevices::default();
    let uart_dev = VirtualUart::new();
    let uart_handle = uart_dev.handle();
    devices
        .uarts
        .insert(spec.uart_name.to_string(), Box::new(uart_dev));
    configure_devices(&mut devices);

    let (mut machine, handles) =
        SocBuilder::build_with_engine(&config, svd_xml.as_deref(), devices, CpuEngine::Interp)?;

    let default_load = parse_u64_addr(&config.entry_addr)?;
    let fw_path = root.join(spec.fw_rel);
    let image = FirmwareLoader::load_file(&fw_path, default_load)?;
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)?;
    }
    SocBuilder::apply_initial_words(&config, machine.address_space_mut())?;
    SocBuilder::apply_esp32_image_header(&config, &image, machine.address_space_mut())?;
    if (config.arch == SocArchConfig::Riscv32 || config.arch == SocArchConfig::Xtensa)
        && let Some(ep) = image.entry_point()
    {
        machine.set_entry_addr(ep);
    }

    configure_handles(&handles);
    machine.reset()?;
    if !spec.uart_rx.is_empty() {
        uart_handle.push_rx(spec.uart_rx);
    }

    Ok(PreparedWorkload::Single {
        machine: Box::new(machine),
        uart: uart_handle,
        run_mode: spec.run_mode,
        expect_uart: spec.expect_uart,
    })
}

fn build_multi_chip() -> Result<PreparedWorkload, String> {
    let root = workspace_root();
    let topo_path = root.join("configs/topologies/stm32f407-esp32c3-uart.json");
    let mut cfg = TopologyBuilder::load(&topo_path)?;

    // Rewrite relative node paths to absolute workspace-root paths so execution is CWD-independent.
    for node in &mut cfg.nodes {
        if let Some(board) = &mut node.board {
            let p = Path::new(board.as_str());
            if !p.is_absolute() {
                *board = root.join(p).to_string_lossy().into_owned();
            }
        }
        if let Some(elf) = &mut node.elf {
            let p = Path::new(elf.as_str());
            if !p.is_absolute() {
                *elf = root.join(p).to_string_lossy().into_owned();
            }
        }
        if let Some(soc) = &mut node.soc {
            let resolved = resolve_soc_path_under(&root, soc)?;
            *soc = resolved.to_string_lossy().into_owned();
        }
    }

    let assembled = TopologyBuilder::build(cfg, CpuEngine::Interp)?;
    Ok(PreparedWorkload::Multi {
        assembled: Box::new(assembled),
        duration_ps: ms_to_ps(5),
    })
}

/// Loads ELF firmware, builds the `SimMachine` / `MultiMachine`, attaches peripherals, and resets.
///
/// This function is intentionally excluded from steady-state measurement in both `perf_bench`
/// and `ci_instr_bench`.
pub fn prepare_workload(id: WorkloadId) -> Result<PreparedWorkload, String> {
    match id {
        WorkloadId::ArmCpuRtos => build_single(
            SingleSpec {
                soc_rel: "stm32f4/stm32f407vg.json",
                fw_rel: "firmware-tests/prebuilt/stm32/stm32f407vg/rtos_pendsv_fpu.elf",
                uart_name: "USART1",
                uart_rx: &[],
                run_mode: RunMode::ForPs(ms_to_ps(50)),
                expect_uart: ":PASS",
            },
            |_| {},
            |_| {},
        ),
        WorkloadId::ArmPeriphDisplay => build_single(
            SingleSpec {
                soc_rel: "stm32f4/stm32f407vg.json",
                fw_rel: "firmware-tests/prebuilt/stm32/stm32f407vg/display_periph.elf",
                uart_name: "USART1",
                uart_rx: &[],
                run_mode: RunMode::ForPs(ms_to_ps(50)),
                expect_uart: ":PASS",
            },
            |devices| {
                let st7789 = SharedDevice::new(St7789::with_pins(
                    240,
                    320,
                    Some(PinMapping::new("A", 4)),
                    PinMapping::new("A", 3),
                    None,
                ));
                devices
                    .spi_slaves
                    .insert("SPI1".to_string(), Box::new(st7789.clone()));
                devices
                    .gpio_listeners
                    .entry("GPIOA".to_string())
                    .or_default()
                    .push((Some(4), Box::new(st7789.clone())));
                devices
                    .gpio_listeners
                    .entry("GPIOA".to_string())
                    .or_default()
                    .push((Some(3), Box::new(st7789)));

                let ssd1306 = Ssd1306I2c::with_address(128, 64, 0x3C);
                devices
                    .i2c_slaves
                    .insert("I2C1".to_string(), Box::new(ssd1306));

                devices.i2c_slaves.insert(
                    "I2C2".to_string(),
                    Box::new(ConstSeqI2cSlave::new(0x50, &[0x11, 0x22, 0x33, 0x44])),
                );
            },
            |_| {},
        ),
        WorkloadId::RiscvIdf => build_single(
            SingleSpec {
                soc_rel: "esp32/esp32c3.json",
                fw_rel: "firmware-tests/prebuilt/esp32/esp32c3/idf_esp32c3.elf",
                uart_name: "UART0",
                uart_rx: b"OK",
                run_mode: RunMode::ForPs(ms_to_ps(200)),
                expect_uart: "ALL_PASS",
            },
            |devices| {
                devices
                    .spi_slaves
                    .insert("SPI2".to_string(), Box::new(LoopbackSpi::new(0xFF)));
                devices.i2c_slaves.insert(
                    "I2C0".to_string(),
                    Box::new(Ssd1306I2c::with_address(128, 64, 0x3C)),
                );
            },
            |handles| {
                if let Some(h) = handles.esp32_gpio_inputs.get("GPIO") {
                    h.set_pin(3, true);
                }
            },
        ),
        WorkloadId::XtensaSmp => build_single(
            SingleSpec {
                soc_rel: "esp32/esp32s3.json",
                fw_rel: "firmware-tests/prebuilt/esp32/esp32s3/smp_sched.elf",
                uart_name: "UART0",
                uart_rx: &[],
                run_mode: RunMode::MaxInsns(2_000_000),
                expect_uart: ":PASS",
            },
            |_| {},
            |_| {},
        ),
        WorkloadId::MultiChip => build_multi_chip(),
    }
}

/// Runs only the steady-state simulation loop for a prepared workload.
pub fn execute_workload(workload: &mut PreparedWorkload) -> Result<WorkloadMetrics, String> {
    match workload {
        PreparedWorkload::Single {
            machine, run_mode, ..
        } => {
            let stats = match *run_mode {
                RunMode::ForPs(ps) => machine.run_for_ps_stats(ps)?,
                RunMode::MaxInsns(n) => machine.run_insns_stats(n)?,
            };
            Ok(WorkloadMetrics {
                insns: stats.insns_executed,
                sim_time_ps: machine.now_ps(),
                events_fired: stats.events_fired,
                interrupts_delivered: stats.interrupts_delivered,
                quantum_count: stats.quantum_count,
                stop_reason: format!("{:?}", stats.stop_reason),
            })
        }
        PreparedWorkload::Multi {
            assembled,
            duration_ps,
        } => {
            let report = assembled.multi.run_for_ps(*duration_ps)?;
            let stop_reason = if let Some((node_id, msg)) = report.fault {
                format!("Fault({node_id}:{msg})")
            } else if report.all_halted {
                "Halted".to_string()
            } else if report.all_wfi {
                "Wfi".to_string()
            } else {
                "BudgetReached".to_string()
            };
            Ok(WorkloadMetrics {
                insns: report.total_insns,
                sim_time_ps: report.global_ps,
                events_fired: report.events_fired,
                interrupts_delivered: report.interrupts_delivered,
                quantum_count: report.windows_executed,
                stop_reason,
            })
        }
    }
}

/// Verifies functional sanity after execution (called outside measured regions).
#[allow(dead_code)]
pub fn verify_workload(workload: &PreparedWorkload) -> Result<(), String> {
    match workload {
        PreparedWorkload::Single {
            uart, expect_uart, ..
        } => {
            let text = String::from_utf8_lossy(&uart.tx_bytes()).into_owned();
            if !text.contains(expect_uart) {
                return Err(format!(
                    "expected UART output containing '{expect_uart}', got '{}'",
                    text.escape_debug()
                ));
            }
            Ok(())
        }
        PreparedWorkload::Multi { assembled, .. } => {
            if assembled.multi.global_ps() == 0 {
                return Err("multi-chip topology did not advance virtual time".to_string());
            }
            Ok(())
        }
    }
}
