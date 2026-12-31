use std::fs;
use std::path::Path;

use rsemu_svd::parse_svd;

#[test]
fn parses_all_five_core_svds() {
    let svd_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/svd");
    let expected = [
        "stm32f1/stm32f103.svd",
        "stm32f4/stm32f407.svd",
        "stm32g4/stm32g431.svd",
        "esp32/esp32c3.svd",
        "esp32/esp32c6.svd",
    ];
    for rel in expected {
        let path = svd_root.join(rel);
        let xml = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let dev =
            parse_svd(&xml).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
        assert!(
            dev.peripherals.len() >= 10,
            "{rel}: expected >= 10 peripherals, got {}",
            dev.peripherals.len()
        );
        let total_regs: usize = dev.peripherals.iter().map(|p| p.registers.len()).sum();
        assert!(
            total_regs >= 100,
            "{rel}: expected >= 100 registers, got {total_regs}"
        );
    }
}
