//! SoC assembly builder converting a `SocConfig` into a runnable `SimMachine`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use rsemu_core::{
    AddressSpace, AliasRegion, AnalogSource, BitBandRegion, ClockTree, CoreSpec, CpuBackend,
    FirmwareImage, GpioListener, I2cSlave, InterruptController, MemorySegment, MmioPeripheral,
    SimMachine, SpiSlave, UartDevice, WifiMedium,
};
use rsemu_cpu_interp::{
    ArmMProfile as InterpArmMProfile, InterpArmM, InterpRiscv32, InterpXtensa,
    Riscv32Profile as InterpRiscv32Profile, XtensaProfile,
};
#[cfg(feature = "unicorn")]
use rsemu_cpu_unicorn::{ArmMProfile, Riscv32Profile, UnicornArmM, UnicornRiscv32};
use rsemu_ip_esp32::{
    Esp32C3Efuse, Esp32C3Gpio, Esp32C3I2c, Esp32C3IntController, Esp32C3IntMatrixLayout,
    Esp32C3IntMatrixMmio, Esp32C3IntMatrixState, Esp32C3RtcCntl, Esp32C3Spi, Esp32C3System,
    Esp32C3Systimer, Esp32C3Timg, Esp32C3Uart, Esp32ClicController, Esp32ClicIntMtxMmio,
    Esp32ClicMmio, Esp32ClicState, Esp32Extmem, Esp32GpioInputHandle, Esp32GpioLayout,
    Esp32I2cAnaMst, Esp32IntMtxMmio, Esp32IntPri, Esp32LpTimer, Esp32LpWdt, Esp32Mspi,
    Esp32P4HpSysClkrst, Esp32Pcr, Esp32PcrLayout, Esp32PhyStub, Esp32PlicController,
    Esp32PlicMxMmio, Esp32PlicState, Esp32Pmu, Esp32Rng, Esp32SarAdc, Esp32Sens, Esp32SmpBootState,
    Esp32WifiMac, Esp32XtensaIntController, Esp32XtensaIntMatrixMmio, Esp32XtensaIntMatrixState,
    ExtmemVariant, encode_rom_stub, encode_xtensa_j, encode_xtensa_rom_stub, rom_rv32_md5,
    rom_xtensa_md5,
};
use rsemu_ip_stm32::{
    AdcInputHandle, AdcVariant, ArmNvicController, ArmNvicState, DwtMmio, ExtiHandle, FpuMmio,
    GpioInputHandle, NvicMmio, RccVariant, ScbMmio, StirMmio, Stm32Adc, Stm32Dbgmcu, Stm32DmaV1,
    Stm32DmaV2, Stm32Exti, Stm32Flash, Stm32GpioV1, Stm32GpioV2, Stm32I2cV1, Stm32I2cV2,
    Stm32OtgFs, Stm32Pwr, Stm32Rcc, Stm32Rtc, Stm32SpiV1, Stm32SpiV2, Stm32Timer, Stm32UsartV1,
    Stm32UsartV2, SysTickMmio,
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
    pub wifi: HashMap<String, Box<dyn WifiMedium>>,
    /// Optional raw Mask ROM image loaded directly into `IROM_MASK` (disables synthetic stubs).
    pub rom_image: Option<Vec<u8>>,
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
    #[default]
    Interp,
    /// Native Unicorn/QEMU TCG backend (`rsemu-cpu-unicorn`).
    #[cfg(feature = "unicorn")]
    Unicorn,
}

/// Assembles declarative `SocConfig` manifests into live `SimMachine` instances.
pub struct SocBuilder;

impl SocBuilder {
    /// Applies declarative `initial_words` from `SocConfig` into `space` whenever the target
    /// 4-byte slot is currently zero (preserving any bytes explicitly provided by a firmware image).
    pub fn apply_initial_words(config: &SocConfig, space: &mut AddressSpace) -> Result<(), String> {
        for entry in &config.initial_words {
            let addr = parse_u64_addr(&entry.addr)?;
            let val = parse_u64_addr(&entry.value)? as u32;
            let mut cur = [0u8; 4];
            if space.read_mem_bytes(addr, &mut cur).is_err() || cur == [0, 0, 0, 0] {
                space.load_bytes(addr, &val.to_le_bytes())?;
            }
        }
        Ok(())
    }

    /// Synthesizes a 24-byte `esp_image_header_t` (+ 8-byte first segment header) at
    /// `page_addr` for any ESP32 DROM/IROM 64 KB page that contains an `esp_app_desc_t`
    /// (`magic_word = 0xABCD5432` at `page_addr + 0x20`) or starts at `page_addr + 0x20`,
    /// when `page_addr..page_addr+0x20` is currently all zero.
    pub fn apply_esp32_image_header(
        config: &SocConfig,
        image: &FirmwareImage,
        space: &mut AddressSpace,
    ) -> Result<(), String> {
        if config.arch == SocArchConfig::ArmM {
            return Ok(());
        }
        let chip_id: u16 = match config.id.as_str() {
            "esp32c3" => 0x0005,
            "esp32s3" => 0x0009,
            "esp32c6" => 0x000D,
            "esp32h2" => 0x0010,
            _ => return Ok(()),
        };
        let entry = image.entry_point().unwrap_or(0) as u32;
        let seg_count = image.segments().len().clamp(1, 16) as u8;
        const ESP_APP_DESC_MAGIC: [u8; 4] = 0xABCD_5432u32.to_le_bytes();
        let mut target_pages: Vec<(u64, u64, usize)> = Vec::new();
        for seg in image.segments() {
            let in_flash = config.memory_regions.iter().any(|r| {
                !r.writable
                    && matches!(r.name.as_str(), "DROM" | "IROM" | "ROM")
                    && parse_u64_addr(&r.start)
                        .ok()
                        .zip(parse_u64_addr(&r.size).ok())
                        .is_some_and(|(s, sz)| seg.load_address >= s && seg.load_address < s + sz)
            });
            if !in_flash {
                continue;
            }
            if (seg.load_address & 0xFFFF) == 0x0020 {
                let hdr_addr = seg.load_address - 0x20;
                // Prefer the page carrying esp_app_desc_t (handles merged dummy+appdesc segments
                // like ESP-IDF's 0x3c000020 PT_LOAD whose real appdesc sits at 0x3c020020).
                let mut found_appdesc = false;
                let mut off = 0usize;
                while off + 0x24 <= seg.bytes.len() {
                    if seg.bytes[off..off + 4] == ESP_APP_DESC_MAGIC
                        && ((seg.load_address + off as u64) & 0xFFFF) == 0x0020
                    {
                        let page = seg.load_address + off as u64 - 0x20;
                        target_pages.push((page, page + 0x20, seg.bytes.len() - off));
                        found_appdesc = true;
                        break;
                    }
                    off += 0x10000;
                }
                if !found_appdesc {
                    target_pages.push((hdr_addr, seg.load_address, seg.bytes.len()));
                }
            }
        }
        for (hdr_addr, data_addr, data_len) in target_pages {
            let mut cur = [0u8; 32];
            if space.read_mem_bytes(hdr_addr, &mut cur).is_ok() && cur != [0u8; 32] {
                continue;
            }
            let mut hdr = [0u8; 32];
            hdr[0] = 0xE9; // ESP_IMAGE_HEADER_MAGIC
            hdr[1] = seg_count;
            hdr[2] = 0x02; // DIO
            hdr[3] = 0x20; // 40MHz / 4MB
            hdr[4..8].copy_from_slice(&entry.to_le_bytes());
            hdr[8] = 0xEE; // wp_pin disabled
            hdr[12..14].copy_from_slice(&chip_id.to_le_bytes());
            hdr[18..20].copy_from_slice(&0x00C7u16.to_le_bytes()); // max_chip_rev_full = v1.99
            hdr[24..28].copy_from_slice(&(data_addr as u32).to_le_bytes());
            hdr[28..32].copy_from_slice(&(data_len as u32).to_le_bytes());
            space.load_bytes(hdr_addr, &hdr)?;
        }
        // Seed Flash MMU entries (0x600C_5000) for ELF-loaded DROM/IROM 64 KB pages on C3/S3
        // so `esp_mmu_vaddr_to_paddr` sees them as mapped while unused pages remain INVALID.
        if matches!(config.id.as_str(), "esp32c3" | "esp32s3") {
            let mut clocks = rsemu_core::ClockTree::new();
            let mut sched = rsemu_core::EventScheduler::new();
            let mut intc = rsemu_core::NullInterruptController;
            let mut stop = false;
            let mut env = rsemu_core::DispatchEnv {
                now_ps: 0,
                clocks: &mut clocks,
                scheduler: &mut sched,
                intc: &mut intc,
                stop_requested: &mut stop,
                dma_override: None,
            };
            for seg in image.segments() {
                if seg.bytes.is_empty() {
                    continue;
                }
                let base = if (0x3C00_0000..0x3C40_0000).contains(&seg.load_address) {
                    0x3C00_0000u64
                } else if (0x4200_0000..0x4240_0000).contains(&seg.load_address) {
                    0x4200_0000u64
                } else {
                    continue;
                };
                let first_page = (seg.load_address - base) / 0x1_0000;
                let last_page = (seg.load_address + seg.bytes.len() as u64 - 1 - base) / 0x1_0000;
                for vpage in first_page..=last_page {
                    let mmu_addr = 0x600C_5000 + vpage * 4;
                    // Physical page index >= 1 so it never collides with flash page 0 (partition table).
                    let _ = space.write(
                        mmu_addr,
                        rsemu_core::AccessWidth::Word,
                        (vpage as u32) + 1,
                        &mut env,
                    );
                }
            }
        }
        Ok(())
    }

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

    /// Assembles a `SimMachine` using the default engine (`Interp`).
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

        let mut flash_iap: Option<(u64, usize, Arc<AtomicBool>)> = None;
        for region in &config.memory_regions {
            let start = parse_u64_addr(&region.start)?;
            let size = parse_u64_addr(&region.size)? as usize;
            let mut seg = MemorySegment::new(
                region.name.clone(),
                start,
                size,
                region.writable,
                region.executable,
            );
            if config.arch == SocArchConfig::ArmM
                && !region.writable
                && region.executable
                && start == 0x0800_0000
            {
                let gate = Arc::new(AtomicBool::new(false));
                seg.program_gate = Some(gate.clone());
                flash_iap = Some((start, size, gate));
            }
            space.add_segment(seg);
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

        let mut smp_core1_intc: Option<Box<dyn InterruptController>> = None;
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
                space.register_peripheral(0xE000_1000, 0x1000, Box::new(DwtMmio::new()));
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
                space.register_peripheral(0xE000_EF00, 0x4, Box::new(StirMmio::new(state.clone())));
                space.register_peripheral(0xE000_EF30, 0x20, Box::new(FpuMmio::new(state.clone())));
                Box::new(ArmNvicController::new(state))
            }
            IntcConfig::Esp32c2IntMatrix | IntcConfig::Esp32c3IntMatrix => {
                let base = match &config.intc_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x600C_2000,
                };
                let layout = if config.intc == IntcConfig::Esp32c2IntMatrix {
                    Esp32C3IntMatrixLayout::C2
                } else {
                    Esp32C3IntMatrixLayout::C3
                };
                let state = Esp32C3IntMatrixState::shared();
                space.register_peripheral(
                    base,
                    0x1000,
                    Box::new(
                        Esp32C3IntMatrixMmio::new("INT_MATRIX", state.clone()).with_layout(layout),
                    ),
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
                let num_sources = if config.id == "esp32h2" { 65 } else { 77 };
                let state = Esp32PlicState::shared();
                space.register_peripheral(
                    mtx_base,
                    0x1000,
                    Box::new(Esp32IntMtxMmio::with_num_sources(
                        "INT_MATRIX",
                        state.clone(),
                        num_sources,
                    )),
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
                let status_base = match config.id.as_str() {
                    "esp32c61" => 0x108,
                    "esp32p4" => 0x200,
                    "esp32s31" => 0x2A8,
                    _ => 0x150,
                };
                let state = Esp32ClicState::shared();
                space.register_peripheral(
                    mtx_base,
                    0x1000,
                    Box::new(
                        Esp32ClicIntMtxMmio::new("INT_MATRIX", state.clone())
                            .with_status_base(status_base),
                    ),
                );
                space.register_peripheral(
                    clic_base,
                    0x2000,
                    Box::new(Esp32ClicMmio::new("CLIC", state.clone())),
                );
                Box::new(Esp32ClicController::new(state))
            }
            IntcConfig::Esp32XtensaIntMatrix => {
                let base = match &config.intc_base {
                    Some(raw) => parse_u64_addr(raw)?,
                    None => 0x600C_2000,
                };
                let state = Esp32XtensaIntMatrixState::shared();
                let status_base = if config.id == "esp32s3" { 0x18C } else { 0x190 };
                space.register_peripheral(
                    base,
                    0x800,
                    Box::new(
                        Esp32XtensaIntMatrixMmio::for_core("INT_MATRIX", state.clone(), 0)
                            .with_status_base(status_base),
                    ),
                );
                if config.cores >= 2 {
                    let core1_base = match &config.intc_core1_base {
                        Some(raw) => parse_u64_addr(raw)?,
                        None => base + 0x800,
                    };
                    space.register_peripheral(
                        core1_base,
                        0x800,
                        Box::new(
                            Esp32XtensaIntMatrixMmio::for_core(
                                "INT_MATRIX_CORE1",
                                state.clone(),
                                1,
                            )
                            .with_status_base(status_base),
                        ),
                    );
                    smp_core1_intc = Some(Box::new(Esp32XtensaIntController::for_core(
                        state.clone(),
                        1,
                    )));
                }
                Box::new(Esp32XtensaIntController::for_core(state, 0))
            }
        };

        // Pre-build EXTI controllers so GPIO ports can always attach an ExtiHandle
        // regardless of peripheral ordering in the SoC JSON manifest.
        let mut default_exti: Option<ExtiHandle> = None;
        for p in &config.peripherals {
            if p.ip == "stm32.exti" {
                let base = parse_u64_addr(&p.base)?;
                let size = parse_u64_addr(&p.size)?;
                let exti = Stm32Exti::new(&p.name, Stm32Exti::default_line_irqs());
                let h = exti.handle();
                if default_exti.is_none() {
                    default_exti = Some(h.clone());
                }
                handles.stm32_exti.insert(p.name.clone(), h);
                space.register_peripheral(base, size, Box::new(exti));
            }
        }

        let default_adc_variant = infer_adc_variant(config);
        let default_esp32_pins = infer_esp32_gpio_pins(config);
        let smp_boot = if config.arch == SocArchConfig::Xtensa && config.cores >= 2 {
            Some(Esp32SmpBootState::shared())
        } else {
            None
        };

        for p in &config.peripherals {
            if p.ip == "stm32.exti" {
                continue;
            }
            let base = parse_u64_addr(&p.base)?;
            let size = parse_u64_addr(&p.size)?;
            let periph = build_peripheral(
                p,
                default_adc_variant,
                default_esp32_pins,
                default_exti.as_ref(),
                flash_iap.as_ref(),
                smp_boot.as_ref(),
                &mut devices,
                &mut handles,
            )?;
            space.register_peripheral(base, size, periph);
        }

        if let Some(rom_bytes) = devices.rom_image.take() {
            let rom_region = config
                .memory_regions
                .iter()
                .find(|r| r.name == "IROM_MASK")
                .ok_or_else(|| "cannot load rom_image: SoC has no IROM_MASK region".to_string())?;
            let start = parse_u64_addr(&rom_region.start)?;
            let max_len = parse_u64_addr(&rom_region.size)? as usize;
            let len = rom_bytes.len().min(max_len);
            if rom_bytes.len() > max_len {
                tracing::warn!(
                    rom_len = rom_bytes.len(),
                    max_len,
                    "Mask ROM image larger than IROM_MASK; truncating"
                );
            }
            space.load_bytes(start, &rom_bytes[..len])?;
        } else {
            let mut stub_pool_addr = config
                .memory_regions
                .iter()
                .find(|r| r.name == "IROM_MASK")
                .and_then(|r| {
                    let s = parse_u64_addr(&r.start).ok()?;
                    let sz = parse_u64_addr(&r.size).ok()?;
                    Some(s + sz.saturating_sub(0x1000))
                });
            let mut xtensa_pool_addr = config
                .memory_regions
                .iter()
                .find(|r| r.name == "IROM_MASK")
                .and_then(|r| {
                    let s = parse_u64_addr(&r.start).ok()?;
                    let sz = parse_u64_addr(&r.size).ok()?;
                    if sz > 0x10000 {
                        Some(s + 0x10000)
                    } else {
                        None
                    }
                });
            let mut md5_blob_loaded = false;
            for stub in &config.rom_stubs {
                let addr = parse_u64_addr(&stub.addr)?;
                if config.arch == SocArchConfig::Xtensa {
                    if let Some(target) = match stub.kind.as_str() {
                        "md5_init" => Some(rom_xtensa_md5::XTENSA_MD5_INIT_ADDR),
                        "md5_update" => Some(rom_xtensa_md5::XTENSA_MD5_UPDATE_ADDR),
                        "md5_final" => Some(rom_xtensa_md5::XTENSA_MD5_FINAL_ADDR),
                        _ => None,
                    } {
                        if !md5_blob_loaded {
                            space.load_bytes(
                                rom_xtensa_md5::XTENSA_MD5_BASE,
                                &rom_xtensa_md5::XTENSA_MD5_BLOB,
                            )?;
                            md5_blob_loaded = true;
                        }
                        let off = (target as i64 - addr as i64) as i32;
                        let jmp = encode_xtensa_j(off)?;
                        space.load_bytes(addr, &jmp)?;
                        continue;
                    }
                    let code = encode_xtensa_rom_stub(&stub.kind)?;
                    if code.len() > 12
                        && let Some(pool) = xtensa_pool_addr.as_mut()
                    {
                        let target = *pool;
                        space.load_bytes(target, &code)?;
                        *pool += ((code.len() as u64) + 3) & !3;
                        let off = (target as i64 - addr as i64) as i32;
                        let jmp = encode_xtensa_j(off)?;
                        space.load_bytes(addr, &jmp)?;
                    } else {
                        space.load_bytes(addr, &code)?;
                    }
                    continue;
                }
                if let Some(target) = match stub.kind.as_str() {
                    "md5_init" => Some(rom_rv32_md5::RV32_MD5_INIT_ADDR),
                    "md5_update" => Some(rom_rv32_md5::RV32_MD5_UPDATE_ADDR),
                    "md5_final" => Some(rom_rv32_md5::RV32_MD5_FINAL_ADDR),
                    _ => None,
                } {
                    if !md5_blob_loaded {
                        space.load_bytes(
                            rom_rv32_md5::RV32_MD5_BASE,
                            &rom_rv32_md5::RV32_MD5_BLOB,
                        )?;
                        md5_blob_loaded = true;
                    }
                    let off = (target as i64) - (addr as i64);
                    let jal = encode_rv32_jal_x0(off)?;
                    space.load_bytes(addr, &jal.to_le_bytes())?;
                    continue;
                }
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
        }

        Self::apply_initial_words(config, &mut space)?;

        let entry_addr = parse_u64_addr(&config.entry_addr)?;
        if config.arch == SocArchConfig::Xtensa && config.cores >= 2 {
            let profile = match config.cpu_profile.as_str() {
                "lx6" => XtensaProfile::Lx6,
                "lx7" => XtensaProfile::Lx7,
                other => return Err(format!("unknown Xtensa cpu_profile '{other}'")),
            };
            #[cfg(feature = "unicorn")]
            if engine == CpuEngine::Unicorn {
                tracing::info!(
                    soc = %config.id,
                    "Unicorn 2.x does not support Xtensa; using pure-Rust InterpXtensa SMP backend"
                );
            }
            let (cpu0, cpu1) = InterpXtensa::new_smp_pair(profile)?;
            let intc1 = smp_core1_intc.ok_or_else(|| {
                "multi-core Xtensa SoC requires esp32_xtensa_int_matrix".to_string()
            })?;
            let (core1_entry, core1_started) = match &config.core1_entry_addr {
                Some(raw) => (parse_u64_addr(raw)?, true),
                None => (entry_addr, false),
            };
            let mut machine = SimMachine::new_smp(
                vec![
                    CoreSpec {
                        cpu: Box::new(cpu0),
                        intc,
                        entry_addr,
                        started: true,
                    },
                    CoreSpec {
                        cpu: Box::new(cpu1),
                        intc: intc1,
                        entry_addr: core1_entry,
                        started: core1_started,
                    },
                ],
                space,
                clocks,
                config.cpu_clock_domain.clone(),
            )?;
            if let Some(init_sp) = infer_initial_sp(config)? {
                machine.set_initial_sp(1, init_sp);
                machine.set_core_initial_sp(1, 1, init_sp.saturating_sub(0x2000));
            }
            return Ok((machine, handles));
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
                    "rv32imafc" => InterpRiscv32Profile::Rv32Imafc,
                    other => return Err(format!("unknown RISC-V cpu_profile '{other}'")),
                };
                Box::new(InterpRiscv32::new(profile)?)
            }
            (_, SocArchConfig::Xtensa) => {
                let profile = match config.cpu_profile.as_str() {
                    "lx6" => XtensaProfile::Lx6,
                    "lx7" => XtensaProfile::Lx7,
                    other => return Err(format!("unknown Xtensa cpu_profile '{other}'")),
                };
                #[cfg(feature = "unicorn")]
                if engine == CpuEngine::Unicorn {
                    tracing::info!(
                        soc = %config.id,
                        "Unicorn 2.x does not support Xtensa; using pure-Rust InterpXtensa backend"
                    );
                }
                Box::new(InterpXtensa::new(profile)?)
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
            (CpuEngine::Unicorn, SocArchConfig::Riscv32) => match config.cpu_profile.as_str() {
                "rv32imc" => Box::new(UnicornRiscv32::new(Riscv32Profile::Rv32Imc)?),
                "rv32imac" => Box::new(UnicornRiscv32::new(Riscv32Profile::Rv32Imac)?),
                "rv32imafc" => {
                    tracing::info!(
                        soc = %config.id,
                        "Unicorn backend is deprecated and lacks RV32F support; using pure-Rust InterpRiscv32 (RV32IMAFC)"
                    );
                    Box::new(InterpRiscv32::new(InterpRiscv32Profile::Rv32Imafc)?)
                }
                other => return Err(format!("unknown RISC-V cpu_profile '{other}'")),
            },
        };

        let mut machine = SimMachine::new(
            cpu,
            space,
            intc,
            clocks,
            config.cpu_clock_domain.clone(),
            entry_addr,
        );
        match config.arch {
            SocArchConfig::Riscv32 => {
                if let Some(init_sp) = infer_initial_sp(config)? {
                    machine.set_initial_sp(2, init_sp);
                }
            }
            SocArchConfig::Xtensa => {
                if let Some(init_sp) = infer_initial_sp(config)? {
                    machine.set_initial_sp(1, init_sp);
                }
            }
            SocArchConfig::ArmM => {}
        }
        Ok((machine, handles))
    }
}

fn infer_adc_variant(config: &SocConfig) -> AdcVariant {
    let id = config.id.to_ascii_lowercase();
    let name = config.name.to_ascii_lowercase();
    if id.starts_with("stm32f1") || name.starts_with("stm32f1") {
        AdcVariant::F1
    } else if id.starts_with("stm32g4") || name.starts_with("stm32g4") {
        AdcVariant::G4
    } else {
        AdcVariant::F4
    }
}

fn infer_esp32_gpio_pins(config: &SocConfig) -> usize {
    let id = config.id.to_ascii_lowercase();
    let name = config.name.to_ascii_lowercase();
    let s = if id.starts_with("esp32") { &id } else { &name };
    if s.starts_with("esp32p4")
        || s.starts_with("esp32-p4")
        || s.starts_with("esp32s31")
        || s.starts_with("esp32-s31")
    {
        55
    } else if s.starts_with("esp32s3") || s.starts_with("esp32-s3") {
        49
    } else if s.starts_with("esp32s2") || s.starts_with("esp32-s2") {
        43
    } else if s.starts_with("esp32c61") || s.starts_with("esp32-c61") {
        30
    } else if s.starts_with("esp32c6") || s.starts_with("esp32-c6") {
        31
    } else if s.starts_with("esp32c5") || s.starts_with("esp32-c5") {
        29
    } else if s.starts_with("esp32h2") || s.starts_with("esp32-h2") {
        28
    } else if s.starts_with("esp32c2") || s.starts_with("esp32-c2") {
        21
    } else if s == "esp32" {
        34
    } else {
        22
    }
}

fn infer_initial_sp(config: &SocConfig) -> Result<Option<u64>, String> {
    if let Some(raw) = &config.initial_sp {
        return Ok(Some(parse_u64_addr(raw)?));
    }
    let ram = config
        .memory_regions
        .iter()
        .find(|r| r.writable && (r.name == "RAM" || r.name == "DRAM"))
        .or_else(|| config.memory_regions.iter().find(|r| r.writable));
    let Some(region) = ram else {
        return Ok(None);
    };
    let start = parse_u64_addr(&region.start)?;
    let size = parse_u64_addr(&region.size)?;
    if size < 0x100 {
        return Ok(None);
    }
    Ok(Some((start + size - 0x100) & !0xF))
}

#[allow(clippy::too_many_arguments)]
fn build_peripheral(
    p: &SocPeripheralConfig,
    default_adc_variant: AdcVariant,
    default_esp32_pins: usize,
    default_exti: Option<&ExtiHandle>,
    flash_iap: Option<&(u64, usize, Arc<AtomicBool>)>,
    smp_boot: Option<&Arc<Mutex<Esp32SmpBootState>>>,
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
        "stm32.flash" => {
            let mut flash = Stm32Flash::new(&p.name);
            if let Some((base, size, gate)) = flash_iap {
                flash = flash.with_flash_gate(*base, *size, gate.clone());
            }
            Ok(Box::new(flash))
        }
        "stm32.rtc" => Ok(Box::new(Stm32Rtc::new(&p.name))),
        "stm32.otg_fs" => {
            let uart = devices
                .uarts
                .remove(&p.name)
                .or_else(|| devices.uarts.remove("OTG_FS"));
            Ok(Box::new(Stm32OtgFs::new(&p.name, p.irq, uart)))
        }
        "stm32.dbgmcu" => Ok(Box::new(Stm32Dbgmcu::new(
            &p.name,
            param_u64(p, "idcode", 0x1001_6413) as u32,
        ))),
        "stm32.gpio.v1" => {
            let port = p
                .params
                .get("port")
                .and_then(|s| s.chars().next())
                .unwrap_or('A');
            let mut gpio = Stm32GpioV1::new(&p.name, port);
            if let Some(exti) = default_exti {
                gpio.attach_exti(exti.clone());
            }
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
            if let Some(exti) = default_exti {
                gpio.attach_exti(exti.clone());
            }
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
        "stm32.adc" | "stm32.adc.f1" | "stm32.adc.f4" | "stm32.adc.g4" => {
            let variant = match p.ip.as_str() {
                "stm32.adc.f1" => AdcVariant::F1,
                "stm32.adc.f4" => AdcVariant::F4,
                "stm32.adc.g4" => AdcVariant::G4,
                _ => match p
                    .params
                    .get("variant")
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("f1") => AdcVariant::F1,
                    Some("f4") => AdcVariant::F4,
                    Some("g4") => AdcVariant::G4,
                    _ => default_adc_variant,
                },
            };
            let adc = Stm32Adc::new_with_variant(
                &p.name,
                clk,
                p.irq,
                devices.analog_sources.remove(&p.name),
                variant,
            );
            handles
                .stm32_adc_inputs
                .insert(p.name.clone(), adc.input_handle());
            Ok(Box::new(adc))
        }
        "esp32c3.system" => {
            let mut sys = if p.irqs.is_empty() {
                Esp32C3System::new(&p.name)
            } else {
                let mut sw_irqs = [None; 4];
                for (i, v) in p.irqs.iter().take(4).enumerate() {
                    sw_irqs[i] = *v;
                }
                Esp32C3System::with_sw_irqs(&p.name, sw_irqs)
            };
            if p.params.contains_key("pll_max_hz") || p.params.contains_key("pll_apb_hz") {
                sys = sys.with_pll_clocks(
                    param_u64(p, "pll_max_hz", 160_000_000),
                    param_u64(p, "pll_apb_hz", 80_000_000),
                );
            }
            if let Some(boot) = smp_boot {
                sys = sys.with_smp_boot(boot.clone());
            }
            Ok(Box::new(sys))
        }
        "esp32.rng" => {
            let data_offset = param_u64(p, "data_offset", 0x0B0);
            let seed = param_u64(p, "seed", 0xCAFE_BABE_1234_5678);
            Ok(Box::new(Esp32Rng::new(&p.name, data_offset, seed)))
        }
        "esp32.wifi_mac" => Ok(Box::new(Esp32WifiMac::new(
            &p.name,
            p.irq,
            devices.wifi.remove(&p.name),
        ))),
        "esp32.phy_stub" => {
            let mut presets = HashMap::new();
            for (k, v) in &p.params {
                if let Some(off_str) = k.strip_prefix("preset_")
                    && let (Ok(off), Ok(val)) = (parse_u64_addr(off_str), parse_u64_addr(v))
                {
                    presets.insert(off, val as u32);
                }
            }
            if presets.is_empty() {
                Ok(Box::new(Esp32PhyStub::new(&p.name)))
            } else {
                Ok(Box::new(Esp32PhyStub::with_presets(&p.name, presets)))
            }
        }
        "esp32c3.rtc_cntl" => {
            let mut rtc = Esp32C3RtcCntl::new(&p.name);
            if let Some(boot) = smp_boot {
                rtc = rtc.with_smp_boot(boot.clone());
            }
            Ok(Box::new(rtc))
        }
        "esp32.pcr" => {
            let mut pcr = Esp32Pcr::new(
                &p.name,
                param_u64(p, "sysclk_offset", 0x110),
                param_u64(p, "xtal_mhz", 40) as u32,
            );
            if let Some(raw) = p.params.get("spll_mhz")
                && let Ok(mhz) = parse_u64_addr(raw)
            {
                pcr = pcr.with_spll_mhz(mhz as u32);
            }
            if matches!(
                p.params.get("layout").map(|s| s.as_str()),
                Some("v2") | Some("V2")
            ) {
                pcr = pcr.with_layout(Esp32PcrLayout::V2);
            }
            if let Some(raw) = p.params.get("cpu_freq_offset")
                && let Ok(off) = parse_u64_addr(raw)
            {
                pcr = pcr.with_cpu_freq_offset(off);
            }
            if let Some(raw) = p.params.get("bus_clk_update_offset")
                && let Ok(off) = parse_u64_addr(raw)
            {
                pcr = pcr.with_bus_clk_update_offset(off);
            }
            for (k, v) in &p.params {
                if let Some(off_str) = k.strip_prefix("word_")
                    && let (Ok(off), Ok(val)) = (parse_u64_addr(off_str), parse_u64_addr(v))
                {
                    pcr = pcr.with_preset(off, val as u32);
                }
            }
            Ok(Box::new(pcr))
        }
        "esp32.pmu" => Ok(Box::new(Esp32Pmu::new(&p.name))),
        "esp32.hp_sys_clkrst" => Ok(Box::new(Esp32P4HpSysClkrst::new(&p.name))),
        "esp32.lp_wdt" => Ok(Box::new(Esp32LpWdt::new(&p.name))),
        "esp32.lp_timer" => Ok(Box::new(Esp32LpTimer::new(
            &p.name,
            param_u64(p, "freq_hz", 136_000),
        ))),
        "esp32.i2c_ana_mst" => {
            let mut mst = Esp32I2cAnaMst::new(&p.name);
            if let Some(raw) = p.params.get("cal_done_offset")
                && let Ok(off) = parse_u64_addr(raw)
            {
                mst = mst.with_cal_done_offset(off);
            }
            Ok(Box::new(mst))
        }
        "esp32.extmem" => {
            let variant = match p.params.get("variant") {
                Some(raw) => ExtmemVariant::from_param(raw)?,
                None => ExtmemVariant::C3,
            };
            Ok(Box::new(Esp32Extmem::new(&p.name, variant)))
        }
        "esp32.mspi" => {
            let mut mspi = Esp32Mspi::new(&p.name);
            if let Some(raw) = p.params.get("jedec_id")
                && let Ok(id) = parse_u64_addr(raw)
            {
                mspi = mspi.with_jedec_id(id as u32);
            }
            Ok(Box::new(mspi))
        }
        "esp32.saradc" => Ok(Box::new(Esp32SarAdc::new(&p.name, p.irq))),
        "esp32.sens" => Ok(Box::new(Esp32Sens::new(&p.name))),
        "esp32.intpri" => {
            let mut irqs = [22u32, 23, 24, 25];
            for (dst, &src) in irqs.iter_mut().zip(p.irqs.iter()) {
                if let Some(irq) = src {
                    *dst = irq;
                }
            }
            Ok(Box::new(Esp32IntPri::new(&p.name, irqs)))
        }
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
            let num_pins = param_u64(p, "num_pins", default_esp32_pins as u64) as usize;
            let layout = match p.params.get("layout").map(|s| s.as_str()) {
                Some("v2") | Some("V2") => Esp32GpioLayout::V2,
                _ => Esp32GpioLayout::V1,
            };
            let mut gpio = Esp32C3Gpio::with_num_pins(&p.name, p.irq, num_pins).with_layout(layout);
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
