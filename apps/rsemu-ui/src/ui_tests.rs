//! Headless `rune::Runtime` tests verifying 4-section navigation, vendor-grouped SoC catalog,
//! 2-layer Board List -> 3-column Board Editor with real dropdowns, SVD heatmaps, collapsible
//! sidebars, Dark/Light theme, and Zh/En i18n.

use rune::{Env, Runtime};

use super::*;
use crate::catalog::new_soc_template;
use crate::sim_host::MmioHeat;

fn click(rt: &mut Runtime<AppState>, key: &str) {
    rt.try_click(key)
        .unwrap_or_else(|e| panic!("click '{key}' failed: {e:?}"));
}

#[test]
fn sections_board_editor_dropdowns_and_sidebars_work() {
    let _ = std::fs::remove_file(repo_root().join("configs/ui_settings.json"));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(AppState::new(), view::view, (1280.0, 760.0), env);
    rt.frame(0.0);
    assert!(rt.state.host.is_some());
    assert!(rt.state.catalog.len() > 300);

    // 1. Run demo via UI button and verify live MMIO access heatmap lights up real peripherals
    click(&mut rt, "btn-run-pass");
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

    // 2. Switch to SoC section, verify vendor group collapse works
    click(&mut rt, "nav-soc");
    assert!(rt.find("soc-save").is_some());
    assert!(rt.find("soc-import-btn").is_some());
    click(&mut rt, "soc-vendor-ST (STM32)");
    assert!(rt.state.collapsed_vendors.contains("ST (STM32)"));
    click(&mut rt, "soc-vendor-ST (STM32)");
    assert!(!rt.state.collapsed_vendors.contains("ST (STM32)"));

    // 3. Switch to Board section -> Layer 1 (Board List) -> Create New Board -> Layer 2 (Editor)
    click(&mut rt, "nav-board");
    assert_eq!(rt.state.board_subpage, BoardSubPage::List);
    assert!(rt.find("btn-new-board").is_some());
    click(&mut rt, "btn-new-board");
    assert_eq!(rt.state.board_subpage, BoardSubPage::Editor);
    assert!(rt.find("board-back").is_some());

    // 4. Add a TMP102 sensor from the Peripheral Library and verify real dropdown opens & selects
    let prev_count = rt.state.editing_board.as_ref().unwrap().peripherals.len();
    click(&mut rt, "lib-add-Tmp102");
    let new_count = rt.state.editing_board.as_ref().unwrap().peripherals.len();
    assert_eq!(new_count, prev_count + 1);
    let tmp_id = rt.state.selected_component_id.unwrap();
    let dd_trig = format!("dd-trig-tmp-addr-{tmp_id}");
    click(&mut rt, &dd_trig);
    assert_eq!(
        rt.state.open_dropdown.as_deref(),
        Some(format!("tmp-addr-{tmp_id}").as_str())
    );
    let dd_opt = format!("dd-opt-tmp-addr-{tmp_id}-0x49");
    click(&mut rt, &dd_opt);
    assert_eq!(rt.state.open_dropdown, None);
    let addr = rt
        .state
        .editing_board
        .as_ref()
        .unwrap()
        .peripherals
        .iter()
        .find(|p| p.id == tmp_id)
        .and_then(|p| p.address);
    assert_eq!(addr, Some(0x49));

    // Return to Board List without leaving stray files
    click(&mut rt, "board-back");
    assert_eq!(rt.state.board_subpage, BoardSubPage::List);

    // 5. Settings: switch Theme & Language
    click(&mut rt, "nav-settings");
    click(&mut rt, "set-theme-light");
    click(&mut rt, "set-lang-en");
    assert_eq!(rt.state.settings.theme, ThemeMode::Light);
    assert_eq!(rt.state.settings.lang, Language::En);

    // 6. Return to Debug and collapse both sidebars via UI buttons
    click(&mut rt, "nav-debug");
    click(&mut rt, "btn-toggle-left");
    click(&mut rt, "btn-collapse-right");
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
