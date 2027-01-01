//! Headless `rune::Runtime` tests verifying navigation, collapsible rails, SVD heatmaps,
//! Dark/Light theme, Chinese/English i18n, SoC catalog, and project serialization.

use rune::{Env, Runtime};

use super::*;
use crate::sim_host::MmioHeat;

#[test]
fn sections_collapse_theme_and_lang_switch_cleanly() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(AppState::new(), view::view, (1280.0, 760.0), env);
    rt.frame(0.0);
    assert!(rt.state.host.is_some());
    assert!(rt.state.catalog.len() > 300);

    // Run demo via UI button and verify live MMIO access heatmap lights up real peripherals
    let (rx, ry) = rt.find("btn-run-pass").unwrap();
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    let gpioa_heat = rt
        .state
        .host
        .as_ref()
        .unwrap()
        .mmio_periph_heat(0x4002_0000, 0x400)
        .0;
    assert_ne!(
        gpioa_heat,
        MmioHeat::Idle,
        "GPIOA should light up in SVD heatmap after demo runs"
    );

    // Switch through all 4 sections via actual left nav clicks
    for (nav_key, expected_key) in [
        ("nav-soc", "soc-save"),
        ("nav-board", "btn-save-board"),
        ("nav-settings", "set-theme-light"),
    ] {
        let (x, y) = rt.find(nav_key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.find(expected_key).is_some(),
            "{expected_key} visible after clicking {nav_key}"
        );
    }

    // Toggle theme and language via actual buttons
    let (tx, ty) = rt.find("set-theme-light").unwrap();
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    let (lx, ly) = rt.find("set-lang-en").unwrap();
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.settings.theme, ThemeMode::Light);
    assert_eq!(rt.state.settings.lang, Language::En);

    // Return to Debug and collapse both sidebars via UI buttons
    let (dx, dy) = rt.find("nav-debug").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(1.0 / 60.0);
    let (clx, cly) = rt.find("btn-toggle-left").unwrap();
    rt.pointer_down(clx, cly);
    rt.pointer_up(clx, cly);
    let (crx, cry) = rt.find("btn-collapse-right").unwrap();
    rt.pointer_down(crx, cry);
    rt.pointer_up(crx, cry);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("right-sidebar-collapsed").is_some());
    assert!(rt.state.settings.left_collapsed);
    assert!(rt.state.settings.right_collapsed);

    // Clean up persisted ui_settings.json created during test run
    let _ = std::fs::remove_file(repo_root().join("configs/ui_settings.json"));
}

#[test]
fn project_and_soc_template_roundtrip() {
    let proj = ProjectConfig {
        name: "demo".to_string(),
        soc: "stm32f407".to_string(),
        firmware_path: "fw.elf".to_string(),
        board: BoardConfig::default_for("stm32f407", "fw.elf", false),
        breakpoints: vec![SavedBreakpoint {
            addr: 0x0800_077A,
            label: Some("main".to_string()),
        }],
        svd_periph: "GPIOA".to_string(),
        svd_reg: "ODR".to_string(),
    };
    let json = serde_json::to_string(&proj).expect("serialize project");
    let back: ProjectConfig = serde_json::from_str(&json).expect("deserialize project");
    assert_eq!(proj, back);

    // Ensure new SoC template passes SocBuilder schema validation
    let tpl = new_soc_template("stm32f4_test");
    rsemu_soc::SocBuilder::load_config_str(&tpl).expect("template must validate");
}
