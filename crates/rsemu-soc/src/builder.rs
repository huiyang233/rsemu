//! SoC assembly builder converting a `SocConfig` into a runnable `SimMachine`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use rsemu_core::{
    AddressSpace, AliasRegion, AnalogSource, BitBandRegion, ClockTree, CpuBackend, GpioListener,
    I2cSlave, InterruptController, MemorySegment, MmioPeripheral, SimMachine, SpiSlave, UartDevice,
};
use rsemu_cpu_interp::{
    ArmMProfile as InterpArmMProfile, InterpArmM, InterpRiscv32,
    Riscv32Profile as InterpRiscv32Profile,
};
#[cfg(feature = "unicorn")]
use rsemu_cpu_unicorn::{ArmMProfile, Riscv32Profile, UnicornArmM, UnicornRiscv32};
use rsemu_ip_esp32::{
    Esp32C3Efuse, Esp32C3Gpio, Esp32C3I2c, Esp32C3IntController, Esp32C3IntMatrixMmio,
    Esp32C3IntMatrixState, Esp32C3RtcCntl, Esp32C3Spi, Esp32C3System, Esp32C3Systimer, Esp32C3Timg,
    Esp32C3Uart, Esp32ClicController, Esp32ClicIntMtxMmio, Esp32ClicMmio, Esp32ClicState,
    Esp32GpioInputHandle, Esp32I2cAnaMst, Esp32IntMtxMmio, Esp32LpTimer, Esp32LpWdt, Esp32Pcr,
    Esp32PlicController, Esp32PlicMxMmio, Esp32PlicState, Esp32Pmu, encode_rom_stub,
};
use rsemu_ip_stm32::{
    AdcInputHandle, ArmNvicController, ArmNvicState, DwtMmio, ExtiHandle, GpioInputHandle,
    NvicMmio, RccVariant, ScbMmio, Stm32Adc, Stm32DmaV1, Stm32DmaV2, Stm32Exti, Stm32Flash,
    Stm32GpioV1, Stm32GpioV2, Stm32I2cV1, Stm32I2cV2, Stm32Pwr, Stm32Rcc, Stm32SpiV1, Stm32SpiV2,
    Stm32Timer, Stm32UsartV1, Stm32UsartV2, SysTickMmio,
};
use rsemu_svd::parse_svd;

use crate::schema::{IntcConfig, SocArchConfig, SocConfig, SocPeripheralConfig, parse_u64_addr};

/// Optional external board devices attached to named on-chip peripherals during assembly.
pub type GpioListenerBinding = (Option<u8>, Box<dyn GpioListener>);

#[derive(Default)]
pub struct BoardDevices {
    pub uarts: HashMap<String, Box<dyn UartDevice>>,
    pub spi_slaves: HashMap<String, Box<dyn SpiSlave>>,
    pub i2c_slaves: HashMap<String, Box<dyn I2cSlave>>,
    pub gpio_listeners: HashMap<String, Vec<GpioListenerBinding>>,
    pub analog_sources: HashMap<String, Box<dyn AnalogSource>>,
}

/// Interactive input/event handles returned after assembling an SoC.
#[derive(Default)]
pub struct BoardHandles {
    pub stm32_gpio_inputs: HashMap<String, GpioInputHandle>,
    pub stm32_adc_inputs: HashMap<String, AdcInputHandle>,
    pub stm32_exti: HashMap<String, ExtiHandle>,
    pub esp32_gpio_inputs: HashMap<String, Esp32GpioInputHandle>,
}

/// Selectable CPU execution backend for `SocBuilder::build_with_engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CpuEngine {
    /// Pure-Rust, WASM-compatible interpreter backend (`rsemu-cpu-interp`).
    #[cfg_attr(not(feature = "unicorn"), default)]
    Interp,
    /// Native Unicorn/QEMU TCG backend (`rsemu-cpu-unicorn`).
    #[cfg(feature = "unicorn")]
    #[cfg_attr(feature = "unicorn", default)]
    Unicorn,
}

/// Assembles declarative `SocConfig` manifests into live `SimMachine` instances.
pub struct SocBuilder;

impl SocBuilder {
    /// Parses a `SocConfig` JSON manifest from an in-memory string (WASM-friendly).
    pub fn load_config_str(raw: &str) -> Result<SocConfig, String> {
        serde_json::from_str(raw).map_err(|e| format!("failed to parse SoC config: {e}"))
    }

    /// Loads a `SocConfig` JSON file from disk.
    pub fn load_config(path: &Path) -> Result<SocConfig, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read SoC config '{}': {e}", path.display()))?;
        Self::load_config_str(&raw)
            .map_err(|e| format!("failed to parse SoC config '{}': {e}", path.display()))
    }

    /// Assembles a `SimMachine` using the default engine (`Unicorn` when enabled, else `Interp`).
    pub fn build(
        config: &SocConfig,
        svd_xml: Option<&str>,
        devices: BoardDevices,
    ) -> Result<(SimMachine, BoardHandles), String> {
        Self::build_with_engine(config, svd_xml, devices, CpuEngine::default())
    }

    /// Assembles a `SimMachine` with an explicitly chosen CPU backend engine.
    pub fn build_with_engine(
        config: &SocConfig,
        svd_xml: Option<&str>,
        mut devices: BoardDevices,
        engine: CpuEngine,
    ) -> Result<(SimMachine, BoardHandles), String> {
        let mut space = AddressSpace::new();
        let mut handles = BoardHandles::default();
        let mut clocks = ClockTree::new();
        for (domain, &hz) in &config.default_clocks {
            clocks.set_hz(domain, hz);
        }

        for region in &config.memory_regions {
            let start = parse_u64_addr(&region.start)?;
            let size = parse_u64_addr(&region.size)? as usize;
            space.add_segment(MemorySegment::new(
                region.name.clone(),
                start,
                size,
                region.writable,
                region.executable,
            ));
        }
        for alias in &config.aliases {
            space.add_alias(AliasRegion {
                alias_start: parse_u64_addr(&alias.alias_start)?,
                size: parse_u64_addr(&alias.size)?,
                target_start: parse_u64_addr(&alias.target_start)?,
            });
        }
        for bb in &config.bitbands {
            space.add_bitband(BitBandRegion {
                alias_start: parse_u64_addr(&bb.alias_start)?,
                alias_end: parse_u64_addr(&bb.alias_end)?,
                target_base: parse_u64_addr(&bb.target_base)?,
            });
        }
        for fb in &config.fallback_ranges {
            let start = parse_u64_addr(&fb.start)?;
            let end = parse_u64_addr(&fb.end)?;
            space.add_fallback_range(start..end);
        }
        if let Some(xml) = svd_xml {
            let parsed = parse_svd(xml).map_err(|e| format!("SVD parse failed: {e}"))?;
            space.seed_fallback_from_svd(&parsed.peripherals);
        }

        let intc: Box<dyn InterruptController> = match config.intc {
            IntcConfig::ArmNvic => {
                let cpuid = match config.cpu_profile.as_str() {
                    "cortex_m0" | "cortex_m0plus" => 0x410C_C200,
                    "cortex_m3" => 0x412F_C231,
                    "cortex_m7" => 0x411F_C271,
                    "cortex_m33" => 0x410F_D214,
                    _ => 0x410F_C241,
                };
                let state = ArmNvicState::shared(cpuid);
                space.register_peripheral(0xE000_1000, 0x100, Box::new(DwtMmio::new()));
                space.register_peripheral(
                    0xE000_E010,
                    0x10,
                    Box::new(SysTickMmio::new(state.clone())),
                );
                space.register_peripheral(
                    0xE000_E100,
                    0xC00,
                    Box::new(NvicMmio::new(state.clone())),
                );
                space.register_peripheral(
                    0xE000_ED00,
                    0x100,
                    Box::new(ScbMmio::new(state.clone())),
                );
                Box::new(ArmNvicController::new(state))
            }
            IntcConfig::Esp32c3IntMatrix => {
                let base = match &config.intc_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x600C_2000,
                };
                let state = Esp32C3IntMatrixState::shared();
                space.register_peripheral(
                    base,
                    0x1000,
                    Box::new(Esp32C3IntMatrixMmio::new("INT_MATRIX", state.clone())),
                );
                Box::new(Esp32C3IntController::new(state))
            }
            IntcConfig::Esp32Plic => {
                let mtx_base = match &config.intc_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x6001_0000,
                };
                let plic_base = match &config.intc_ctrl_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x2000_1000,
                };
                let state = Esp32PlicState::shared();
                space.register_peripheral(
                    mtx_base,
                    0x1000,
                    Box::new(Esp32IntMtxMmio::new("INT_MATRIX", state.clone())),
                );
                space.register_peripheral(
                    plic_base,
                    0x1000,
                    Box::new(Esp32PlicMxMmio::new("PLIC_MX", state.clone())),
                );
                Box::new(Esp32PlicController::new(state))
            }
            IntcConfig::Esp32Clic => {
                let mtx_base = match &config.intc_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x6001_0000,
                };
                let clic_base = match &config.intc_ctrl_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x2080_0000,
                };
                let state = Esp32ClicState::shared();
                space.register_peripheral(
                    mtx_base,
                    0x1000,
                    Box::new(Esp32ClicIntMtxMmio::new("INT_MATRIX", state.clone())),
                );
                space.register_peripheral(
                    clic_base,
                    0x2000,
                    Box::new(Esp32ClicMmio::new("CLIC", state.clone())),
                );
                Box::new(Esp32ClicController::new(state))
            }
        };

        for p in &config.peripherals {
            let base = parse_u64_addr(&p.base)?;
            let size = parse_u64_addr(&p.size)?;
            let periph = build_peripheral(p, &mut devices, &mut handles)?;
            space.register_peripheral(base, size, periph);
        }

        let mut stub_pool_addr = config
            .memory_regions
            .iter()
            .find(|r| r.name == "IROM_MASK")
            .and_then(|r| {
                let s = parse_u64_addr(&r.start).ok()?;
                let sz = parse_u64_addr(&r.size).ok()?;
                Some(s + sz.saturating_sub(0x1000))
            });
        for stub in &config.rom_stubs {
            let addr = parse_u64_addr(&stub.addr)?;
            let code = encode_rom_stub(&stub.kind)?;
            if code.len() > 4
                && let Some(pool) = stub_pool_addr.as_mut()
            {
                let target = *pool;
                space.load_bytes(target, &code)?;
                *pool += ((code.len() as u64) + 3) & !3;
                let off = (target as i64) - (addr as i64);
                let jal = encode_rv32_jal_x0(off)?;
                space.load_bytes(addr, &jal.to_le_bytes())?;
            } else {
                space.load_bytes(addr, &code)?;
            }
        }

        let cpu: Box<dyn CpuBackend> = match (engine, config.arch) {
            (CpuEngine::Interp, SocArchConfig::ArmM) => {
                let profile = match config.cpu_profile.as_str() {
                    "cortex_m0" => InterpArmMProfile::CortexM0,
                    "cortex_m0plus" => InterpArmMProfile::CortexM0Plus,
                    "cortex_m3" => InterpArmMProfile::CortexM3,
                    "cortex_m4" => InterpArmMProfile::CortexM4,
                    "cortex_m7" => InterpArmMProfile::CortexM7,
                    "cortex_m33" => InterpArmMProfile::CortexM33,
                    other => return Err(format!("unknown ARM-M cpu_profile '{other}'")),
                };
                Box::new(InterpArmM::new(profile)?)
            }
            (CpuEngine::Interp, SocArchConfig::Riscv32) => {
                let profile = match config.cpu_profile.as_str() {
                    "rv32imc" => InterpRiscv32Profile::Rv32Imc,
                    "rv32imac" => InterpRiscv32Profile::Rv32Imac,
                    other => return Err(format!("unknown RISC-V cpu_profile '{other}'")),
                };
                Box::new(InterpRiscv32::new(profile)?)
            }
            #[cfg(feature = "unicorn")]
            (CpuEngine::Unicorn, SocArchConfig::ArmM) => {
                let profile = match config.cpu_profile.as_str() {
                    "cortex_m0" => ArmMProfile::CortexM0,
                    "cortex_m0plus" => ArmMProfile::CortexM0Plus,
                    "cortex_m3" => ArmMProfile::CortexM3,
                    "cortex_m4" => ArmMProfile::CortexM4,
                    "cortex_m7" => ArmMProfile::CortexM7,
                    "cortex_m33" => ArmMProfile::CortexM33,
                    other => return Err(format!("unknown ARM-M cpu_profile '{other}'")),
                };
                Box::new(UnicornArmM::new(profile)?)
            }
            #[cfg(feature = "unicorn")]
            (CpuEngine::Unicorn, SocArchConfig::Riscv32) => {
                let profile = match config.cpu_profile.as_str() {
                    "rv32imc" => Riscv32Profile::Rv32Imc,
                    "rv32imac" => Riscv32Profile::Rv32Imac,
                    other => return Err(format!("unknown RISC-V cpu_profile '{other}'")),
                };
                Box::new(UnicornRiscv32::new(profile)?)
            }
        };

        let entry_addr = parse_u64_addr(&config.entry_addr)?;
        let machine = SimMachine::new(
            cpu,
            space,
            intc,
            clocks,
            config.cpu_clock_domain.clone(),
            entry_addr,
        );
        Ok((machine, handles))
    }
}

fn build_peripheral(
    p: &SocPeripheralConfig,
    devices: &mut BoardDevices,
    handles: &mut BoardHandles,
) -> Result<Box<dyn MmioPeripheral>, String> {
    let clk = p.clock_domain.as_deref().unwrap_or("pclk1").to_string();
    match p.ip.as_str() {
        "stm32.rcc.f1" => Ok(Box::new(Stm32Rcc::new(
            &p.name,
            RccVariant::F1,
            param_u64(p, "hsi_hz", 8_000_000),
            param_u64(p, "hse_hz", 8_000_000),
        ))),
        "stm32.rcc.f4" => Ok(Box::new(Stm32Rcc::new(
            &p.name,
            RccVariant::F4,
            param_u64(p, "hsi_hz", 16_000_000),
            param_u64(p, "hse_hz", 8_000_000),
        ))),
        "stm32.rcc.g4" => Ok(Box::new(Stm32Rcc::new(
            &p.name,
            RccVariant::G4,
            param_u64(p, "hsi_hz", 16_000_000),
            param_u64(p, "hse_hz", 8_000_000),
        ))),
        "stm32.pwr" => Ok(Box::new(Stm32Pwr::new(
            &p.name,
            param_u64(p, "csr_offset", 0x04),
        ))),
        "stm32.flash" => Ok(Box::new(Stm32Flash::new(&p.name))),
        "stm32.gpio.v1" => {
            let port = p
                .params
                .get("port")
                .and_then(|s| s.chars().next())
                .unwrap_or('A');
            let mut gpio = Stm32GpioV1::new(&p.name, port);
            if let Some(listeners) = devices.gpio_listeners.remove(&p.name) {
                for (pin, listener) in listeners {
                    gpio.add_listener(pin, listener);
                }
            }
            handles
                .stm32_gpio_inputs
                .insert(p.name.clone(), gpio.input_handle());
            Ok(Box::new(gpio))
        }
        "stm32.gpio.v2" => {
            let port = p
                .params
                .get("port")
                .and_then(|s| s.chars().next())
                .unwrap_or('A');
            let mut gpio = Stm32GpioV2::new(&p.name, port);
            if let Some(listeners) = devices.gpio_listeners.remove(&p.name) {
                for (pin, listener) in listeners {
                    gpio.add_listener(pin, listener);
                }
            }
            handles
                .stm32_gpio_inputs
                .insert(p.name.clone(), gpio.input_handle());
            Ok(Box::new(gpio))
        }
        "stm32.exti" => {
            let exti = Stm32Exti::new(&p.name, Stm32Exti::default_line_irqs());
            handles.stm32_exti.insert(p.name.clone(), exti.handle());
            Ok(Box::new(exti))
        }
        "stm32.usart.v1" => Ok(Box::new(Stm32UsartV1::new(
            &p.name,
            clk,
            p.irq,
            devices.uarts.remove(&p.name),
        ))),
        "stm32.usart.v2" => Ok(Box::new(Stm32UsartV2::new(
            &p.name,
            clk,
            p.irq,
            devices.uarts.remove(&p.name),
        ))),
        "stm32.spi.v1" => Ok(Box::new(Stm32SpiV1::new(
            &p.name,
            clk,
            p.irq,
            devices.spi_slaves.remove(&p.name),
        ))),
        "stm32.spi.v2" => Ok(Box::new(Stm32SpiV2::new(
            &p.name,
            clk,
            p.irq,
            devices.spi_slaves.remove(&p.name),
        ))),
        "stm32.i2c.v1" => Ok(Box::new(Stm32I2cV1::new(
            &p.name,
            clk,
            p.irq,
            devices.i2c_slaves.remove(&p.name),
        ))),
        "stm32.i2c.v2" => Ok(Box::new(Stm32I2cV2::new(
            &p.name,
            clk,
            p.irq,
            devices.i2c_slaves.remove(&p.name),
        ))),
        "stm32.tim" => Ok(Box::new(Stm32Timer::new(&p.name, clk, p.irq))),
        "stm32.dma.v1" => {
            let mut irqs = [None; 7];
            for (i, v) in p.irqs.iter().take(7).enumerate() {
                irqs[i] = *v;
            }
            Ok(Box::new(Stm32DmaV1::new(&p.name, clk, irqs)))
        }
        "stm32.dma.v2" => {
            let mut irqs = [None; 8];
            for (i, v) in p.irqs.iter().take(8).enumerate() {
                irqs[i] = *v;
            }
            Ok(Box::new(Stm32DmaV2::new(&p.name, clk, irqs)))
        }
        "stm32.adc" => {
            let adc = Stm32Adc::new(&p.name, clk, p.irq, devices.analog_sources.remove(&p.name));
            handles
                .stm32_adc_inputs
                .insert(p.name.clone(), adc.input_handle());
            Ok(Box::new(adc))
        }
        "esp32c3.system" => Ok(Box::new(Esp32C3System::new(&p.name))),
        "esp32c3.rtc_cntl" => Ok(Box::new(Esp32C3RtcCntl::new(&p.name))),
        "esp32.pcr" => Ok(Box::new(Esp32Pcr::new(
            &p.name,
            param_u64(p, "sysclk_offset", 0x110),
            param_u64(p, "xtal_mhz", 40) as u32,
        ))),
        "esp32.pmu" => Ok(Box::new(Esp32Pmu::new(&p.name))),
        "esp32.lp_wdt" => Ok(Box::new(Esp32LpWdt::new(&p.name))),
        "esp32.lp_timer" => Ok(Box::new(Esp32LpTimer::new(
            &p.name,
            param_u64(p, "freq_hz", 136_000),
        ))),
        "esp32.i2c_ana_mst" => Ok(Box::new(Esp32I2cAnaMst::new(&p.name))),
        "esp32c3.efuse" => {
            let mut words = HashMap::new();
            for (k, v) in &p.params {
                if let Some(off_str) = k.strip_prefix("word_")
                    && let (Ok(off), Ok(val)) = (parse_u64_addr(off_str), parse_u64_addr(v))
                {
                    words.insert(off, val as u32);
                }
            }
            if words.is_empty() {
                Ok(Box::new(Esp32C3Efuse::new(&p.name)))
            } else {
                Ok(Box::new(Esp32C3Efuse::with_words(&p.name, words)))
            }
        }
        "esp32c3.uart" => Ok(Box::new(Esp32C3Uart::new(
            &p.name,
            p.clock_domain.as_deref().unwrap_or("apb"),
            p.irq,
            devices.uarts.remove(&p.name),
        ))),
        "esp32c3.gpio" => {
            let mut gpio = Esp32C3Gpio::new(&p.name, p.irq);
            if let Some(listeners) = devices.gpio_listeners.remove(&p.name) {
                for (pin, listener) in listeners {
                    gpio.add_listener(pin, listener);
                }
            }
            handles
                .esp32_gpio_inputs
                .insert(p.name.clone(), gpio.input_handle());
            Ok(Box::new(gpio))
        }
        "esp32c3.systimer" => {
            let mut irqs = [None; 3];
            for (i, v) in p.irqs.iter().take(3).enumerate() {
                irqs[i] = *v;
            }
            Ok(Box::new(Esp32C3Systimer::new(&p.name, irqs)))
        }
        "esp32c3.timg" => Ok(Box::new(Esp32C3Timg::new(
            &p.name,
            p.clock_domain.as_deref().unwrap_or("apb"),
            p.irq,
        ))),
        "esp32c3.spi" => Ok(Box::new(Esp32C3Spi::new(
            &p.name,
            p.clock_domain.as_deref().unwrap_or("apb"),
            p.irq,
            devices.spi_slaves.remove(&p.name),
        ))),
        "esp32c3.i2c" => Ok(Box::new(Esp32C3I2c::new(
            &p.name,
            p.irq,
            devices.i2c_slaves.remove(&p.name),
        ))),
        other => Err(format!(
            "unknown IP type '{other}' for peripheral '{}'",
            p.name
        )),
    }
}

fn encode_rv32_jal_x0(offset: i64) -> Result<u32, String> {
    if !(-1_048_576..=1_048_574).contains(&offset) || (offset & 1) != 0 {
        return Err(format!("RV32 JAL offset {offset} out of range"));
    }
    let imm = offset as u32;
    let b20 = (imm >> 20) & 0x1;
    let b10_1 = (imm >> 1) & 0x3FF;
    let b11 = (imm >> 11) & 0x1;
    let b19_12 = (imm >> 12) & 0xFF;
    Ok((b20 << 31) | (b10_1 << 21) | (b11 << 20) | (b19_12 << 12) | 0x6F)
}

fn param_u64(p: &SocPeripheralConfig, key: &str, default: u64) -> u64 {
    p.params
        .get(key)
        .and_then(|s| parse_u64_addr(s).ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::StopReason;

    fn load_soc(filename: &str) -> SocConfig {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../configs/soc")
            .join(filename);
        SocBuilder::load_config(&path).unwrap()
    }

    #[test]
    fn builds_and_runs_all_four_soc_manifests() {
        for file in ["stm32f103.json", "stm32f407.json", "stm32g431.json"] {
            let cfg = load_soc(file);
            let (mut machine, _handles) =
                SocBuilder::build(&cfg, None, BoardDevices::default()).unwrap();
            let mut flash = vec![0u8; 32];
            flash[0..4].copy_from_slice(&0x2000_2000u32.to_le_bytes());
            flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
            // movs r0, #42; wfi; b .
            flash[8..10].copy_from_slice(&0x202Au16.to_le_bytes());
            flash[10..12].copy_from_slice(&0xBF30u16.to_le_bytes());
            flash[12..14].copy_from_slice(&0xE7FEu16.to_le_bytes());
            machine
                .address_space_mut()
                .load_bytes(0x0800_0000, &flash)
                .unwrap();
            machine.reset().unwrap();
            let report = machine.step_quantum(16).unwrap();
            assert_eq!(report.stop_reason, StopReason::Wfi, "failed for {file}");
            assert_eq!(machine.read_reg(0).unwrap(), 42, "failed for {file}");
        }

        let esp_cfg = load_soc("esp32c3.json");
        let (mut esp, _handles) =
            SocBuilder::build(&esp_cfg, None, BoardDevices::default()).unwrap();
        let entry = parse_u64_addr(&esp_cfg.entry_addr).unwrap();
        let mut prog = vec![0u8; 16];
        // addi a0, x0, 99; wfi; jal x0, 0
        prog[0..4].copy_from_slice(&0x0630_0513u32.to_le_bytes());
        prog[4..8].copy_from_slice(&0x1050_0073u32.to_le_bytes());
        prog[8..12].copy_from_slice(&0x0000_006Fu32.to_le_bytes());
        esp.address_space_mut().load_bytes(entry, &prog).unwrap();
        esp.reset().unwrap();
        let report = esp.step_quantum(16).unwrap();
        assert_eq!(report.stop_reason, StopReason::Wfi);
        assert_eq!(esp.read_reg(10).unwrap(), 99);
    }

    #[test]
    fn builds_and_runs_with_interp_engine() {
        for file in ["stm32f103.json", "stm32f407.json", "stm32g431.json"] {
            let cfg = load_soc(file);
            let (mut machine, _handles) = SocBuilder::build_with_engine(
                &cfg,
                None,
                BoardDevices::default(),
                CpuEngine::Interp,
            )
            .unwrap();
            let mut flash = vec![0u8; 32];
            flash[0..4].copy_from_slice(&0x2000_2000u32.to_le_bytes());
            flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
            flash[8..10].copy_from_slice(&0x202Au16.to_le_bytes());
            flash[10..12].copy_from_slice(&0xBF30u16.to_le_bytes());
            flash[12..14].copy_from_slice(&0xE7FEu16.to_le_bytes());
            machine
                .address_space_mut()
                .load_bytes(0x0800_0000, &flash)
                .unwrap();
            machine.reset().unwrap();
            let report = machine.step_quantum(16).unwrap();
            assert_eq!(
                report.stop_reason,
                StopReason::Wfi,
                "interp failed for {file}"
            );
            assert_eq!(machine.read_reg(0).unwrap(), 42, "interp failed for {file}");
        }

        let esp_cfg = load_soc("esp32c3.json");
        let (mut esp, _handles) = SocBuilder::build_with_engine(
            &esp_cfg,
            None,
            BoardDevices::default(),
            CpuEngine::Interp,
        )
        .unwrap();
        let entry = parse_u64_addr(&esp_cfg.entry_addr).unwrap();
        let mut prog = vec![0u8; 16];
        prog[0..4].copy_from_slice(&0x0630_0513u32.to_le_bytes());
        prog[4..8].copy_from_slice(&0x1050_0073u32.to_le_bytes());
        prog[8..12].copy_from_slice(&0x0000_006Fu32.to_le_bytes());
        esp.address_space_mut().load_bytes(entry, &prog).unwrap();
        esp.reset().unwrap();
        let report = esp.step_quantum(16).unwrap();
        assert_eq!(report.stop_reason, StopReason::Wfi);
        assert_eq!(esp.read_reg(10).unwrap(), 99);
    }

    fn collect_json_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_json_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
                out.push(path);
            }
        }
    }

    #[test]
    fn validates_entire_generated_soc_catalog() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc");
        let mut files = Vec::new();
        collect_json_files(&root, &mut files);
        files.sort();
        assert!(
            files.len() >= 340,
            "expected >= 340 SoC manifests, found {}",
            files.len()
        );
        for path in &files {
            let cfg = SocBuilder::load_config(path)
                .unwrap_or_else(|e| panic!("failed to load {}: {e}", path.display()));
            // Verify every manifest assembles cleanly with zero IP/memory/ROM-stub errors.
            let _ = SocBuilder::build(&cfg, None, BoardDevices::default())
                .unwrap_or_else(|e| panic!("failed to build {}: {e}", path.display()));
        }
    }
}
