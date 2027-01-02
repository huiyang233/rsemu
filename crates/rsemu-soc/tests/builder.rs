use std::fs;
use std::path::{Path, PathBuf};

use rsemu_core::StopReason;
use rsemu_soc::schema::parse_u64_addr;
use rsemu_soc::{BoardDevices, CpuEngine, SocBuilder, SocConfig};

fn load_soc(filename: &str) -> SocConfig {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc");
    for sub in ["", "esp32", "stm32f1", "stm32f4", "stm32g4"] {
        let cand = if sub.is_empty() {
            base.join(filename)
        } else {
            base.join(sub).join(filename)
        };
        if cand.exists() {
            return SocBuilder::load_config(&cand).unwrap();
        }
    }
    let fallback = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("configs/soc")
        .join(filename);
    SocBuilder::load_config(&fallback).unwrap()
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
    let (mut esp, _handles) = SocBuilder::build(&esp_cfg, None, BoardDevices::default()).unwrap();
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
        let (mut machine, _handles) =
            SocBuilder::build_with_engine(&cfg, None, BoardDevices::default(), CpuEngine::Interp)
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
    let (mut esp, _handles) =
        SocBuilder::build_with_engine(&esp_cfg, None, BoardDevices::default(), CpuEngine::Interp)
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

fn collect_json_files(dir: &Path, out: &mut Vec<PathBuf>) {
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
        if path.to_string_lossy().contains("esp32") {
            let mut seen = std::collections::HashSet::new();
            for stub in &cfg.rom_stubs {
                let addr = parse_u64_addr(&stub.addr).unwrap_or_else(|e| {
                    panic!("{}: bad stub addr {}: {e}", path.display(), stub.addr)
                });
                assert!(
                    seen.insert(addr),
                    "{} has duplicate rom_stubs entry at {:#x} (kind='{}')",
                    path.display(),
                    addr,
                    stub.kind
                );
            }
        }
        if path.to_string_lossy().contains("stm32") {
            for p in &cfg.peripherals {
                if matches!(
                    p.ip.as_str(),
                    "stm32.tim"
                        | "stm32.usart.v1"
                        | "stm32.usart.v2"
                        | "stm32.spi.v1"
                        | "stm32.spi.v2"
                        | "stm32.i2c.v1"
                        | "stm32.i2c.v2"
                ) {
                    assert!(
                        p.irq.is_some(),
                        "{} peripheral {} ({}) is missing irq",
                        path.display(),
                        p.name,
                        p.ip
                    );
                }
            }
        }
    }
}

#[test]
fn infers_adc_variants_esp32_pins_and_wires_gpio_exti() {
    use rsemu_core::{
        AccessWidth, ClockTree, DispatchEnv, EventScheduler, NullInterruptController,
    };

    // STM32F103: ADC1 uses F1 variant (CAL bit 2 self-clears, SWSTART bit 22).
    let f1_cfg = load_soc("stm32f1/stm32f103c8.json");
    let (mut f1, f1_handles) = SocBuilder::build(&f1_cfg, None, BoardDevices::default()).unwrap();
    f1_handles.stm32_adc_inputs["ADC1"].set_channel(2, 1234);
    {
        let mut clocks = ClockTree::new();
        clocks.set_hz("pclk1", 16_000_000);
        clocks.set_hz("pclk2", 16_000_000);
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: 0,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
            stop_requested: &mut stop,
            dma_override: None,
        };
        let space = f1.address_space_mut();
        space
            .write(
                0x4001_2408,
                AccessWidth::Word,
                (1 << 0) | (1 << 2),
                &mut env,
            )
            .unwrap();
        assert_eq!(
            space
                .read(0x4001_2408, AccessWidth::Word, &mut env)
                .unwrap()
                & (1 << 2),
            0
        );
        space
            .write(0x4001_2434, AccessWidth::Word, 2, &mut env)
            .unwrap(); // SQ1=2
        space
            .write(
                0x4001_2408,
                AccessWidth::Word,
                (1 << 0) | (1 << 22),
                &mut env,
            )
            .unwrap();
        env.now_ps = rsemu_core::ms_to_ps(1);
        assert_ne!(
            space
                .read(0x4001_2400, AccessWidth::Word, &mut env)
                .unwrap()
                & (1 << 1),
            0
        );
        assert_eq!(
            space
                .read(0x4001_244C, AccessWidth::Word, &mut env)
                .unwrap(),
            1234
        );
    }

    // STM32G431: ADC1 uses G4 ADCv3 variant (ADCAL bit 31, ADEN->ADRDY, DR@0x40).
    let g4_cfg = load_soc("stm32g4/stm32g431cb.json");
    let (mut g4, g4_handles) = SocBuilder::build(&g4_cfg, None, BoardDevices::default()).unwrap();
    g4_handles.stm32_adc_inputs["ADC1"].set_channel(1, 2345);
    {
        let mut clocks = ClockTree::new();
        clocks.set_hz("pclk1", 16_000_000);
        clocks.set_hz("pclk2", 16_000_000);
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: 0,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
            stop_requested: &mut stop,
            dma_override: None,
        };
        let space = g4.address_space_mut();
        space
            .write(0x5000_0008, AccessWidth::Word, 1 << 31, &mut env)
            .unwrap(); // ADCAL
        assert_eq!(
            space
                .read(0x5000_0008, AccessWidth::Word, &mut env)
                .unwrap()
                & (1 << 31),
            0
        );
        space
            .write(0x5000_0008, AccessWidth::Word, 1 << 0, &mut env)
            .unwrap(); // ADEN
        assert_ne!(
            space
                .read(0x5000_0000, AccessWidth::Word, &mut env)
                .unwrap()
                & (1 << 0),
            0
        );
        space
            .write(0x5000_0030, AccessWidth::Word, 1 << 6, &mut env)
            .unwrap(); // SQ1=1
        space
            .write(
                0x5000_0008,
                AccessWidth::Word,
                (1 << 0) | (1 << 2),
                &mut env,
            )
            .unwrap();
        env.now_ps = rsemu_core::ms_to_ps(1);
        assert_ne!(
            space
                .read(0x5000_0000, AccessWidth::Word, &mut env)
                .unwrap()
                & (1 << 2),
            0
        );
        assert_eq!(
            space
                .read(0x5000_0040, AccessWidth::Word, &mut env)
                .unwrap(),
            2345
        );
    }

    // ESP32-P4 GPIO supports up to pin 54 (55 pins), ESP32-C6 supports pin 30 (31 pins).
    let p4_cfg = load_soc("esp32/esp32p4.json");
    let (_p4, p4_handles) = SocBuilder::build(&p4_cfg, None, BoardDevices::default()).unwrap();
    p4_handles.esp32_gpio_inputs["GPIO"].set_pin(54, true);
    assert_ne!(
        p4_handles.esp32_gpio_inputs["GPIO"].get_mask() & (1u64 << 54),
        0
    );

    let c6_cfg = load_soc("esp32/esp32c6.json");
    let (_c6, c6_handles) = SocBuilder::build(&c6_cfg, None, BoardDevices::default()).unwrap();
    c6_handles.esp32_gpio_inputs["GPIO"].set_pin(30, true);
    assert_ne!(
        c6_handles.esp32_gpio_inputs["GPIO"].get_mask() & (1u64 << 30),
        0
    );

    // STM32F407: GPIOA external pin edge drives EXTI line 0 -> NVIC IRQ 6.
    let f4_cfg = load_soc("stm32f4/stm32f407vg.json");
    let (mut f4, f4_handles) =
        SocBuilder::build_with_engine(&f4_cfg, None, BoardDevices::default(), CpuEngine::Interp)
            .unwrap();
    let mut flash = vec![0u8; 32];
    flash[0..4].copy_from_slice(&0x2000_2000u32.to_le_bytes());
    flash[4..8].copy_from_slice(&0x0800_0009u32.to_le_bytes());
    flash[8..10].copy_from_slice(&0xBF30u16.to_le_bytes()); // wfi
    f4.address_space_mut()
        .load_bytes(0x0800_0000, &flash)
        .unwrap();
    f4.reset().unwrap();
    {
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: 0,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
            stop_requested: &mut stop,
            dma_override: None,
        };
        let space = f4.address_space_mut();
        space
            .write(0xE000_E100, AccessWidth::Word, 1 << 6, &mut env)
            .unwrap(); // NVIC ISER0 IRQ 6
        space
            .write(0x4001_3C00, AccessWidth::Word, 1 << 0, &mut env)
            .unwrap(); // EXTI IMR0
        space
            .write(0x4001_3C08, AccessWidth::Word, 1 << 0, &mut env)
            .unwrap(); // EXTI RTSR0
    }
    f4_handles.stm32_gpio_inputs["GPIOA"].set_pin(0, true);
    assert_eq!(f4.poll_external_inputs(), 1);
    assert_eq!(f4.intc_mut().next_pending().map(|p| p.number), Some(6 + 16));
}
