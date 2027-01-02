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

fn temp_settings_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rsemu_ui_test_{}_{tag}.json", std::process::id()))
}

#[test]
fn sections_board_editor_dropdowns_and_sidebars_work() {
    let settings_path = temp_settings_path("sections");
    let _ = std::fs::remove_file(&settings_path);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        AppState::new_for_test(settings_path.clone()),
        view::view,
        (1280.0, 920.0),
        env,
    );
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

    // Clean up isolated temp settings file created during test run
    let _ = std::fs::remove_file(&settings_path);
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

#[test]
fn settings_env_roundtrip_and_backward_compat() {
    use crate::settings::{
        DnsEntrySetting, EnvironmentSettings, PortForwardSetting, WifiApSetting,
        WifiSecuritySetting,
    };

    // Legacy JSON without "env" deserializes cleanly with defaults.
    let legacy = r#"{"theme":"light","lang":"en","left_collapsed":true}"#;
    let parsed: UiSettings = serde_json::from_str(legacy).expect("deserialize legacy settings");
    assert_eq!(parsed.theme, ThemeMode::Light);
    assert_eq!(parsed.lang, Language::En);
    assert!(parsed.left_collapsed);
    assert_eq!(parsed.env, EnvironmentSettings::default());
    assert_eq!(parsed.env.aps.len(), 1);
    assert_eq!(parsed.env.aps[0].ssid, "rsemu-wifi");
    assert_eq!(parsed.env.gateway_ip, "10.10.0.1");
    assert_eq!(parsed.env.subnet_prefix, 24);
    assert_eq!(parsed.env.lease_ip, "10.10.0.2");

    // Full round-trip with custom EnvironmentSettings.
    let custom = UiSettings {
        env: EnvironmentSettings {
            aps: vec![WifiApSetting {
                ssid: "lab-wpa2".to_string(),
                security: WifiSecuritySetting::Wpa2Psk,
                password: "secretpassword".to_string(),
                channel: 6,
                rssi: -52,
                enabled: true,
            }],
            gateway_ip: "192.168.50.1".to_string(),
            subnet_prefix: 24,
            lease_ip: "192.168.50.10".to_string(),
            enable_internet_nat: false,
            join_mcu_softap: false,
            softap_password: String::new(),
            port_forwards: vec![PortForwardSetting {
                host_port: 19090,
                mcu_port: 8080,
            }],
            dns_entries: vec![DnsEntrySetting {
                hostname: "api.local".to_string(),
                ip: "192.168.50.99".to_string(),
            }],
        },
        ..UiSettings::default()
    };
    let json = serde_json::to_string(&custom).expect("serialize settings");
    let back: UiSettings = serde_json::from_str(&json).expect("deserialize settings");
    assert_eq!(custom, back);
}

#[test]
fn env_to_wifi_config_maps_custom_ip_and_wpa2_ap() {
    use std::net::Ipv4Addr;

    use rsemu_net::WifiSecurity;

    use crate::settings::{
        DnsEntrySetting, EnvironmentSettings, PortForwardSetting, WifiApSetting,
        WifiSecuritySetting,
    };

    let env = EnvironmentSettings {
        aps: vec![
            WifiApSetting {
                ssid: "corp-sec".to_string(),
                security: WifiSecuritySetting::Wpa2Psk,
                password: "supersecret".to_string(),
                channel: 11,
                rssi: -38,
                enabled: true,
            },
            WifiApSetting {
                ssid: "guest".to_string(),
                security: WifiSecuritySetting::Open,
                password: String::new(),
                channel: 1,
                rssi: -60,
                enabled: false,
            },
        ],
        gateway_ip: "172.16.10.1".to_string(),
        subnet_prefix: 24,
        lease_ip: "172.16.10.20".to_string(),
        enable_internet_nat: false,
        join_mcu_softap: false,
        softap_password: String::new(),
        port_forwards: vec![PortForwardSetting {
            host_port: 18181,
            mcu_port: 81,
        }],
        dns_entries: vec![DnsEntrySetting {
            hostname: "esp.local".to_string(),
            ip: "172.16.10.20".to_string(),
        }],
    };

    let cfg = env.to_wifi_config().expect("to_wifi_config");
    assert_eq!(cfg.gateway_ip, Ipv4Addr::new(172, 16, 10, 1));
    assert_eq!(cfg.subnet_prefix, 24);
    assert_eq!(cfg.lease_ip, Ipv4Addr::new(172, 16, 10, 20));
    assert!(!cfg.enable_internet_nat);
    assert!(!cfg.join_mcu_softap);
    assert_eq!(cfg.aps.len(), 2);
    assert_eq!(cfg.aps[0].ssid, "corp-sec");
    assert_eq!(cfg.aps[0].security, WifiSecurity::Wpa2Psk);
    assert_eq!(cfg.aps[0].password, "supersecret");
    assert_eq!(cfg.aps[0].channel, 11);
    assert_eq!(cfg.aps[0].bssid, [0x02, 0x52, 0x53, 0x45, 0x4D, 0x00]);
    assert_eq!(cfg.aps[1].bssid, [0x02, 0x52, 0x53, 0x45, 0x4D, 0x01]);
    assert!(!cfg.aps[1].enabled);
    assert_eq!(cfg.port_forwards.len(), 1);
    assert_eq!(cfg.port_forwards[0].host_port, 18181);
    assert_eq!(cfg.port_forwards[0].mcu_port, 81);
    assert_eq!(
        cfg.dns_overrides.get("esp.local"),
        Some(&Ipv4Addr::new(172, 16, 10, 20))
    );
}

#[test]
fn environment_section_add_toggle_and_delete_wpa2_ap() {
    let settings_path = temp_settings_path("env_wpa2");
    let _ = std::fs::remove_file(&settings_path);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        AppState::new_for_test(settings_path.clone()),
        view::view,
        (1280.0, 920.0),
        env,
    );
    rt.frame(0.0);

    click(&mut rt, "nav-env");
    assert_eq!(rt.state.section, Section::Environment);
    assert!(rt.find("env-ap-add").is_some());
    assert!(rt.find("env-apply-save").is_some());

    let start_len = rt.state.settings.env.aps.len();
    rt.state.env_ap_ssid = TextEdit::new("wpa2-test-ap");
    rt.state.env_ap_password = TextEdit::new("12345678");
    rt.invalidate();
    rt.frame(0.0);
    click(&mut rt, "env-ap-sec-toggle");
    assert!(rt.state.env_ap_wpa2);
    click(&mut rt, "env-ap-add");

    assert_eq!(rt.state.settings.env.aps.len(), start_len + 1);
    let new_idx = rt.state.settings.env.aps.len() - 1;
    assert_eq!(rt.state.settings.env.aps[new_idx].ssid, "wpa2-test-ap");
    assert_eq!(
        rt.state.settings.env.aps[new_idx].security,
        crate::settings::WifiSecuritySetting::Wpa2Psk
    );
    assert!(rt.state.settings.env.aps[new_idx].enabled);

    click(&mut rt, &format!("env-ap-toggle-{new_idx}"));
    assert!(!rt.state.settings.env.aps[new_idx].enabled);

    click(&mut rt, &format!("env-ap-del-{new_idx}"));
    assert_eq!(rt.state.settings.env.aps.len(), start_len);

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn network_debug_tab_visibility_matches_target_capability() {
    let settings_path = temp_settings_path("net_tab");
    let _ = std::fs::remove_file(&settings_path);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        AppState::new_for_test(settings_path.clone()),
        view::view,
        (1280.0, 920.0),
        env,
    );
    rt.frame(0.0);

    // Default STM32F407 has no Wi-Fi MAC -> Network tab is hidden.
    assert!(!rt.state.host.as_ref().unwrap().has_network);
    assert!(rt.find("dbg-tab-network").is_none());

    // Switch to ESP32-C3 Wi-Fi -> Network tab appears and opens cleanly.
    rt.state.select_preset(BoardPreset::Esp32c3Wifi);
    rt.invalidate();
    rt.frame(0.0);
    assert!(rt.state.host.as_ref().unwrap().has_network);
    assert!(rt.find("dbg-tab-network").is_some());
    click(&mut rt, "dbg-tab-network");
    assert_eq!(rt.state.debug_tab, DebugTab::Network);
    assert!(rt.find("net-btn-deauth").is_some());
    assert!(rt.find("net-probe-send").is_some());

    // Switch to ESP32-S3 (dual-core Xtensa without ELF yet) -> loads gracefully with Network tab.
    rt.state.select_preset(BoardPreset::Esp32s3);
    rt.invalidate();
    rt.frame(0.0);
    assert!(rt.state.host.as_ref().unwrap().has_network);
    assert_eq!(rt.state.host.as_ref().unwrap().core_count, 2);
    assert!(rt.find("dbg-tab-network").is_some());

    // Switch back to STM32F407 -> auto-switches off Network tab and hides it.
    rt.state.select_preset(BoardPreset::Stm32f4);
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.state.debug_tab, DebugTab::Overview);
    assert!(rt.find("dbg-tab-network").is_none());

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn esp32s3_board_present_and_runs_demo_firmware() {
    let settings_path = temp_settings_path("s3_board");
    let _ = std::fs::remove_file(&settings_path);
    let boards = list_boards(&repo_root());
    let s3_board = boards
        .iter()
        .find(|b| b.config.name == "esp32s3-devkit")
        .expect("esp32s3-devkit board must exist")
        .clone();
    assert!(
        boards.iter().any(|b| b.config.name == "esp32c3-wifi-net"),
        "esp32c3-wifi-net board must exist"
    );

    let mut state = AppState::new_for_test(settings_path.clone());
    state.load_board_for_debug(&s3_board.path);
    assert_eq!(state.host.as_ref().unwrap().soc_name, "esp32s3");
    assert!(state.host.as_ref().unwrap().has_network);

    state.run_demo();
    let uart = &state.host.as_ref().unwrap().telemetry.uart_text;
    assert!(
        uart.contains("ESP32S3_DEMO:PASS"),
        "expected ESP32S3_DEMO:PASS in UART, got: {uart:?}"
    );
    assert!(state.host.as_ref().unwrap().telemetry.led_on);

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn console_uart_and_gdb_tabs_switch_and_execute_commands() {
    let settings_path = temp_settings_path("gdb_tab");
    let _ = std::fs::remove_file(&settings_path);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        AppState::new_for_test(settings_path.clone()),
        view::view,
        (1280.0, 920.0),
        env,
    );
    rt.frame(0.0);

    assert_eq!(rt.state.console_tab, ConsoleTab::Uart);
    assert!(rt.find("uart-input").is_some());

    click(&mut rt, "console-tab-gdb");
    assert_eq!(rt.state.console_tab, ConsoleTab::Gdb);
    assert!(rt.find("gdb-cmd-input").is_some());
    assert!(rt.state.gdb.logs_text().contains("[SIM] Loaded"));

    let mut tx = Tx::default();
    rt.state.gdb_cmd_input = TextEdit::new("help");
    rt.state.send_gdb_command(&mut tx);
    assert!(rt.state.gdb.logs_text().contains("info reg"));

    rt.state.gdb_cmd_input = TextEdit::new("info reg");
    rt.state.send_gdb_command(&mut tx);
    assert!(rt.state.gdb.logs_text().contains("PC"));

    click(&mut rt, "console-tab-uart");
    assert_eq!(rt.state.console_tab, ConsoleTab::Uart);
    assert!(rt.find("uart-input").is_some());

    click(&mut rt, "btn-gdb-badge");
    assert_eq!(rt.state.console_tab, ConsoleTab::Gdb);

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn settings_persist_across_restarts_without_touching_repo_config() {
    let settings_path = temp_settings_path("persist_restart");
    let _ = std::fs::remove_file(&settings_path);
    let s3_board = list_boards(&repo_root())
        .into_iter()
        .find(|b| b.config.name == "esp32s3-devkit")
        .expect("esp32s3-devkit board must exist");

    {
        let mut s = AppState::new_for_test(settings_path.clone());
        s.set_theme(ThemeMode::Light);
        s.set_language(Language::En);
        s.env_ap_ssid = TextEdit::new("persist-ap");
        s.env_ap_password = TextEdit::new("12345678");
        s.env_ap_wpa2 = true;
        s.env_add_ap();
        s.load_board_for_debug(&s3_board.path);
    }

    let restored = AppState::new_for_test(settings_path.clone());
    assert_eq!(restored.settings.theme, ThemeMode::Light);
    assert_eq!(restored.settings.lang, Language::En);
    assert!(
        restored
            .settings
            .env
            .aps
            .iter()
            .any(|ap| ap.ssid == "persist-ap")
    );
    assert_eq!(restored.host.as_ref().unwrap().soc_name, "esp32s3");

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn env_apply_and_save_preserves_port_forward_binding() {
    let settings_path = temp_settings_path("fwd_rebind");
    let _ = std::fs::remove_file(&settings_path);

    let free_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        listener.local_addr().expect("local addr").port()
    };

    let mut s = AppState::new_for_test(settings_path.clone());
    s.settings.env.port_forwards = vec![crate::settings::PortForwardSetting {
        host_port: free_port,
        mcu_port: 80,
    }];
    s.select_preset(BoardPreset::Esp32c3Wifi);
    assert_eq!(
        s.host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .and_then(|m| m.lock().ok())
            .map(|w| w.local_forward_ports())
            .unwrap_or_default(),
        vec![free_port],
        "initial load should bind configured port forward"
    );

    // Clicking Save & Apply rebuilds SimHost; old listener must be released so rebind succeeds.
    s.env_apply_and_save();
    assert_eq!(
        s.host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .and_then(|m| m.lock().ok())
            .map(|w| w.local_forward_ports())
            .unwrap_or_default(),
        vec![free_port],
        "env_apply_and_save must preserve port forward binding without EADDRINUSE"
    );

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn network_capture_toggle_and_logic_analyzer_controls_work() {
    let settings_path = temp_settings_path("net_logic_controls");
    let _ = std::fs::remove_file(&settings_path);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        AppState::new_for_test(settings_path.clone()),
        view::view,
        (1280.0, 920.0),
        env,
    );
    rt.frame(0.0);

    // 1. Network capture toggle on ESP32-C3 Wi-Fi target
    rt.state.select_preset(BoardPreset::Esp32c3Wifi);
    rt.invalidate();
    rt.frame(0.0);
    click(&mut rt, "dbg-tab-network");
    assert!(rt.find("net-btn-capture").is_some());
    assert!(
        rt.state
            .host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .and_then(|m| m.lock().ok())
            .is_some_and(|w| w.is_capturing())
    );
    click(&mut rt, "net-btn-capture");
    assert!(
        !rt.state
            .host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .and_then(|m| m.lock().ok())
            .is_some_and(|w| w.is_capturing())
    );
    click(&mut rt, "net-btn-capture");
    assert!(
        rt.state
            .host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .and_then(|m| m.lock().ok())
            .is_some_and(|w| w.is_capturing())
    );

    // 2. Logic analyzer record/stop + timebase zoom controls in Debugger tab
    click(&mut rt, "dbg-tab-debugger");
    assert!(rt.find("logic-btn-record").is_some());
    assert!(rt.find("logic-scale-100us").is_some());
    assert!(rt.find("logic-export-vcd").is_some());

    assert!(rt.state.host.as_ref().unwrap().logic.recording);
    click(&mut rt, "logic-btn-record");
    assert!(!rt.state.host.as_ref().unwrap().logic.recording);
    click(&mut rt, "logic-btn-record");
    assert!(rt.state.host.as_ref().unwrap().logic.recording);

    click(&mut rt, "logic-scale-100us");
    assert_eq!(
        rt.state.host.as_ref().unwrap().logic.time_scale,
        crate::logic::TimeScale::Us100
    );
    click(&mut rt, "logic-zoom-in");
    assert_eq!(
        rt.state.host.as_ref().unwrap().logic.time_scale,
        crate::logic::TimeScale::Us10
    );
    click(&mut rt, "logic-zoom-out");
    assert_eq!(
        rt.state.host.as_ref().unwrap().logic.time_scale,
        crate::logic::TimeScale::Us100
    );

    let _ = std::fs::remove_file(&settings_path);
}

#[test]
fn board_editor_adds_wireless_rf_components_and_configures_frequency() {
    let settings_path = temp_settings_path("rf_components");
    let _ = std::fs::remove_file(&settings_path);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        AppState::new_for_test(settings_path.clone()),
        view::view,
        (1280.0, 920.0),
        env,
    );
    rt.frame(0.0);

    click(&mut rt, "nav-board");
    click(&mut rt, "btn-new-board");

    // Add all 4 wireless RF components from the Wireless category
    for key in [
        "lib-add-Nrf24l01",
        "lib-add-Sx1262",
        "lib-add-Sx1280",
        "lib-add-TransparentRadio",
    ] {
        click(&mut rt, key);
    }

    let radio_id = rt.state.selected_component_id.unwrap();
    click(&mut rt, &format!("dd-trig-radio-freq-{radio_id}"));
    click(&mut rt, &format!("dd-opt-radio-freq-{radio_id}-433 MHz"));
    let radio = rt
        .state
        .editing_board
        .as_ref()
        .unwrap()
        .peripherals
        .iter()
        .find(|p| p.id == radio_id)
        .unwrap();
    assert_eq!(radio.kind, PeripheralKind::TransparentRadio);
    assert_eq!(radio.freq_mhz, 433);

    // Verify JSON roundtrip preserves RF fields
    let cfg = rt.state.editing_board.as_ref().unwrap().clone();
    let json = serde_json::to_string(&cfg).expect("serialize board with RF");
    let back: BoardConfig = serde_json::from_str(&json).expect("deserialize board with RF");
    assert_eq!(cfg, back);

    let _ = std::fs::remove_file(&settings_path);
}
