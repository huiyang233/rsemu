//! Headless `rune::Runtime` tests verifying all P2 workbench interactions.

use rune::{Env, Runtime};

use super::*;

#[test]
fn workbench_renders_switches_modes_and_steps() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(AppState::new(), view::view, (1280.0, 760.0), env);
    rt.frame(0.0);
    assert!(rt.state.host.is_some());
    assert!(rt.find("oled-screen").is_some());
    assert!(rt.state.catalog.len() > 300, "catalog indexes all 349 SoCs");

    // Step advances instructions
    let (sx, sy) = rt.find("btn-step").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.host.as_ref().unwrap().telemetry.total_insns > 0);

    // Switch to Peripherals mode and add an LED
    let (px, py) = rt.find("mode-peripherals").unwrap();
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mode, ViewMode::Peripherals);
    let before = rt.state.host.as_ref().unwrap().board.peripherals.len();
    rt.state.add_peripheral(PeripheralKind::Led);
    assert_eq!(
        rt.state.host.as_ref().unwrap().board.peripherals.len(),
        before + 1
    );

    // Switch to Debug mode and verify disassembly/hexdump populated
    let (dx, dy) = rt.find("mode-debug").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mode, ViewMode::Debug);
    assert!(!rt.state.cached_hexdump.is_empty());

    // Switch to Logic mode and toggle a probe channel
    let (lx, ly) = rt.find("mode-logic").unwrap();
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.mode, ViewMode::Logic);
    let probes_before = rt.state.host.as_ref().unwrap().board.probes.len();
    rt.state.toggle_probe("PA1");
    assert_eq!(
        rt.state.host.as_ref().unwrap().board.probes.len(),
        probes_before - 1
    );

    // Switch preset to ESP32-C3 and verify clean load
    rt.state.select_preset(BoardPreset::Esp32c3);
    rt.state.run_demo();
    let host = rt.state.host.as_ref().unwrap();
    assert_eq!(host.soc_name, "esp32c3");
    assert!(host.telemetry.uart_text.contains("HAL_C3:RX=OK:PASS"));
}

#[test]
fn breakpoints_and_svd_mmio_bit_edits_work() {
    let mut s = AppState::new();
    s.run_demo();
    let pc = s.host.as_ref().unwrap().telemetry.pc & !1;
    s.toggle_breakpoint(pc, Some("test_bp".into()));
    assert_eq!(s.host.as_ref().unwrap().breakpoints.len(), 1);
    s.toggle_breakpoint(pc, None);
    assert!(s.host.as_ref().unwrap().breakpoints.is_empty());

    // Toggle GPIOA.ODR bit 1 via live MMIO accessor
    if let Some(host) = &mut s.host {
        let odr_addr = host
            .svd
            .as_ref()
            .and_then(|d| d.peripherals.iter().find(|p| p.name == "GPIOA"))
            .and_then(|p| p.registers.iter().find(|r| r.name == "ODR"))
            .map(|r| r.address);
        if let Some(addr) = odr_addr {
            let before = host.read_mmio_u32(addr).unwrap_or(0);
            host.toggle_mmio_bit(addr, 1);
            let after = host.read_mmio_u32(addr).unwrap_or(0);
            assert_eq!(after, before ^ 0x2);
        }
    }
}
