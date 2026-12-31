use std::fs;
use std::path::{Path, PathBuf};

use rsemu_core::StopReason;
use rsemu_soc::schema::parse_u64_addr;
use rsemu_soc::{BoardDevices, CpuEngine, SocBuilder, SocConfig};

fn load_soc(filename: &str) -> SocConfig {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("configs/soc")
        .join(filename);
    // Tests live in crates/rsemu-soc/tests/, so repo root is ../../
    let path = if path.exists() {
        path
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../configs/soc")
            .join(filename)
    };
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
    }
}
