//! `rsemu-ui`: Rune hardware workbench (`SoC` JSON manager, 2-layer `Board` composer with
//! per-component visual cards & real dropdowns, `Debug` dual-tab IDE with live SVD MMIO heatmap,
//! SVG transport icons, collapsible rails, Dark/Light & Zh/En).

#![forbid(unsafe_code)]

mod board;
mod catalog;
mod components;
mod elf_info;
mod gdb_server;
mod i18n;
mod icons;
mod logic;
mod project;
mod settings;
mod sim_host;
mod sim_worker;
mod view;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rsemu_net::{NetProto, PortForward};
use rune::{AppSpec, Pixels, TextEdit, Tx};

use crate::board::{BoardConfig, BoardListItem, PeripheralKind, delete_board_file, list_boards};
use crate::catalog::{
    SocEntry, delete_soc_json, import_soc_json_file, read_soc_json, save_soc_json, scan_soc_catalog,
};
use crate::elf_info::find_symbol_addr;
use crate::gdb_server::{GdbPollAction, GdbServer};
use crate::i18n::Language;
use crate::project::{ProjectConfig, SavedBreakpoint};
use crate::settings::{
    DnsEntrySetting, PortForwardSetting, ThemeMode, UiSettings, WifiApSetting, WifiSecuritySetting,
};
use crate::sim_host::{BoardPreset, OLED_HEIGHT, OLED_WIDTH, SimHost, SpeedMode, repo_root};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    Soc,
    Board,
    Environment,
    #[default]
    Debug,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoardSubPage {
    #[default]
    List,
    Editor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugTab {
    #[default]
    Overview,
    Debugger,
    Network,
}

/// Protocol filter pill active in `DebugTab::Network`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetProtoFilter {
    #[default]
    All,
    Mgmt80211,
    Eapol,
    Dhcp,
    Dns,
    Tcp,
    Udp,
    Icmp,
}

impl NetProtoFilter {
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::Mgmt80211,
        Self::Eapol,
        Self::Dhcp,
        Self::Dns,
        Self::Tcp,
        Self::Udp,
        Self::Icmp,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::All => "net-flt-all",
            Self::Mgmt80211 => "net-flt-80211",
            Self::Eapol => "net-flt-eapol",
            Self::Dhcp => "net-flt-dhcp",
            Self::Dns => "net-flt-dns",
            Self::Tcp => "net-flt-tcp",
            Self::Udp => "net-flt-udp",
            Self::Icmp => "net-flt-icmp",
        }
    }

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::All => crate::i18n::tr(lang, "全部", "All"),
            Self::Mgmt80211 => "802.11",
            Self::Eapol => "EAPOL",
            Self::Dhcp => "DHCP",
            Self::Dns => "DNS",
            Self::Tcp => "TCP",
            Self::Udp => "UDP",
            Self::Icmp => "ICMP",
        }
    }

    pub const fn matches(self, proto: NetProto) -> bool {
        match self {
            Self::All => true,
            Self::Mgmt80211 => matches!(proto, NetProto::Mgmt80211),
            Self::Eapol => matches!(proto, NetProto::Eapol),
            Self::Dhcp => matches!(proto, NetProto::Dhcp),
            Self::Dns => matches!(proto, NetProto::Dns),
            Self::Tcp => matches!(proto, NetProto::Tcp),
            Self::Udp => matches!(proto, NetProto::Udp),
            Self::Icmp => matches!(proto, NetProto::Icmp),
        }
    }
}

/// Non-blocking HTTP GET probe response written by a background thread.
#[derive(Debug, Clone, Default)]
pub struct HttpProbeState {
    pub loading: bool,
    pub status: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightTab {
    #[default]
    Svd,
    Regs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConsoleTab {
    #[default]
    Uart,
    Gdb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ToastKind {
    Success,
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone)]
pub struct ToastNotice {
    pub kind: ToastKind,
    pub title: String,
    pub message: String,
    pub until: Instant,
}

pub struct AppState {
    pub section: Section,
    pub board_subpage: BoardSubPage,
    pub debug_tab: DebugTab,
    pub right_tab: RightTab,
    pub console_tab: ConsoleTab,
    pub settings: UiSettings,
    pub settings_path: PathBuf,
    pub gdb: GdbServer,
    pub gdb_cmd_input: TextEdit,
    pub project_name: String,
    pub speed: SpeedMode,
    pub running: bool,
    pub host: Option<SimHost>,
    pub catalog: Vec<SocEntry>,
    pub boards: Vec<BoardListItem>,
    pub oled_pixels: Pixels,
    oled_rev: u64,
    pub tft_pixels: Pixels,
    tft_rev: u64,
    pub toast: Option<ToastNotice>,

    // Text inputs
    pub uart_input: TextEdit,
    pub fw_path_input: TextEdit,
    pub soc_search_input: TextEdit,
    pub soc_import_path_input: TextEdit,
    pub mem_addr_input: TextEdit,
    pub soc_name_input: TextEdit,
    pub soc_family_input: TextEdit,
    pub soc_json_input: TextEdit,
    pub board_name_input: TextEdit,

    // SoC editor state
    pub selected_soc_edit_name: String,
    pub confirm_delete_soc: bool,
    pub collapsed_vendors: HashSet<String>,

    // Board editor state
    pub editing_board: Option<BoardConfig>,
    pub editing_board_path: Option<PathBuf>,
    pub selected_component_id: Option<u32>,
    pub open_dropdown: Option<String>,
    pub confirm_delete_board: Option<String>,

    // Cached SVD & memory state
    pub selected_svd_periph: String,
    pub selected_svd_reg: String,
    pub cached_svd_val: u32,
    pub mem_view_addr: u32,
    pub cached_hexdump: String,

    // Global Environment editor inputs
    pub env_ap_ssid: TextEdit,
    pub env_ap_password: TextEdit,
    pub env_ap_channel: TextEdit,
    pub env_ap_rssi: TextEdit,
    pub env_ap_wpa2: bool,
    pub env_gw_ip: TextEdit,
    pub env_subnet_prefix: TextEdit,
    pub env_lease_ip: TextEdit,
    pub env_softap_password: TextEdit,
    pub env_fwd_host: TextEdit,
    pub env_fwd_mcu: TextEdit,
    pub env_dns_host: TextEdit,
    pub env_dns_ip: TextEdit,

    // Network debug view state
    pub net_proto_filter: NetProtoFilter,
    pub net_selected_seq: Option<u64>,
    pub net_fwd_host_input: TextEdit,
    pub net_fwd_mcu_input: TextEdit,
    pub net_probe_path_input: TextEdit,
    pub http_probe: Arc<Mutex<HttpProbeState>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self::new_with_options(repo_root().join("configs/ui_settings.json"), true)
    }

    #[cfg(test)]
    pub fn new_for_test(settings_path: PathBuf) -> Self {
        Self::new_with_options(settings_path, false)
    }

    fn new_with_options(settings_path: PathBuf, bind_gdb_tcp: bool) -> Self {
        let root = repo_root();
        let settings = UiSettings::load(&settings_path);
        let env_gw_ip = TextEdit::new(settings.env.gateway_ip.clone());
        let env_subnet_prefix = TextEdit::new(settings.env.subnet_prefix.to_string());
        let env_lease_ip = TextEdit::new(settings.env.lease_ip.clone());
        let env_softap_password = TextEdit::new(settings.env.softap_password.clone());
        let catalog = scan_soc_catalog(&root);
        let boards = list_boards(&root);
        let gdb = GdbServer::new(bind_gdb_tcp);
        let mut s = Self {
            section: Section::Debug,
            board_subpage: BoardSubPage::List,
            debug_tab: DebugTab::Overview,
            right_tab: RightTab::Svd,
            console_tab: ConsoleTab::Uart,
            settings,
            settings_path,
            gdb,
            gdb_cmd_input: TextEdit::new(""),
            project_name: "stm32f407-demo".to_string(),
            speed: SpeedMode::RealTime,
            running: false,
            host: None,
            catalog,
            boards,
            oled_pixels: Pixels::new(),
            oled_rev: 0,
            tft_pixels: Pixels::new(),
            tft_rev: 0,
            toast: None,
            uart_input: TextEdit::new(""),
            fw_path_input: TextEdit::new(""),
            soc_search_input: TextEdit::new(""),
            soc_import_path_input: TextEdit::new(""),
            mem_addr_input: TextEdit::new(""),
            soc_name_input: TextEdit::new(""),
            soc_family_input: TextEdit::new("stm32f4"),
            soc_json_input: TextEdit::new(""),
            board_name_input: TextEdit::new(""),
            selected_soc_edit_name: String::new(),
            confirm_delete_soc: false,
            collapsed_vendors: HashSet::new(),
            editing_board: None,
            editing_board_path: None,
            selected_component_id: None,
            open_dropdown: None,
            confirm_delete_board: None,
            selected_svd_periph: String::new(),
            selected_svd_reg: String::new(),
            cached_svd_val: 0,
            mem_view_addr: 0x0800_0000,
            cached_hexdump: String::new(),
            env_ap_ssid: TextEdit::new(""),
            env_ap_password: TextEdit::new(""),
            env_ap_channel: TextEdit::new("6"),
            env_ap_rssi: TextEdit::new("-45"),
            env_ap_wpa2: false,
            env_gw_ip,
            env_subnet_prefix,
            env_lease_ip,
            env_softap_password,
            env_fwd_host: TextEdit::new("18080"),
            env_fwd_mcu: TextEdit::new("80"),
            env_dns_host: TextEdit::new(""),
            env_dns_ip: TextEdit::new(""),
            net_proto_filter: NetProtoFilter::All,
            net_selected_seq: None,
            net_fwd_host_input: TextEdit::new("18081"),
            net_fwd_mcu_input: TextEdit::new("80"),
            net_probe_path_input: TextEdit::new("/"),
            http_probe: Arc::new(Mutex::new(HttpProbeState::default())),
        };
        // Automatically restore the last saved project, else last board (+ optional firmware).
        let restored_proj = s
            .settings
            .last_project
            .as_deref()
            .is_some_and(|p| Path::new(p).exists())
            && s.try_load_last_project_silent();
        let restored_board = !restored_proj
            && s.settings
                .last_board
                .as_deref()
                .is_some_and(|p| Path::new(p).exists())
            && s.try_load_last_board_silent();
        if !restored_proj && !restored_board {
            s.select_preset(BoardPreset::Stm32f4);
        }
        s.open_soc_in_editor("stm32f407");
        s
    }

    pub fn set_section(&mut self, section: Section) {
        self.section = section;
        self.confirm_delete_soc = false;
        self.confirm_delete_board = None;
        self.open_dropdown = None;
        if section == Section::Board {
            self.boards = list_boards(&repo_root());
        }
    }

    pub fn toggle_dropdown(&mut self, id: &str) {
        if self.open_dropdown.as_deref() == Some(id) {
            self.open_dropdown = None;
        } else {
            self.open_dropdown = Some(id.to_string());
        }
    }

    pub fn toggle_vendor_group(&mut self, vendor: &str) {
        if !self.collapsed_vendors.remove(vendor) {
            self.collapsed_vendors.insert(vendor.to_string());
        }
    }

    pub fn set_debug_tab_debugger(&mut self) {
        self.debug_tab = DebugTab::Debugger;
        self.refresh_hexdump();
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.settings.theme = theme;
        self.persist_settings();
    }

    pub fn set_language(&mut self, lang: Language) {
        self.settings.lang = lang;
        self.persist_settings();
    }

    pub fn toggle_left_sidebar(&mut self) {
        self.settings.left_collapsed = !self.settings.left_collapsed;
        self.persist_settings();
    }

    pub fn set_right_tab(&mut self, tab: RightTab) {
        self.right_tab = tab;
        self.sync_mmio_trace();
        if tab == RightTab::Svd && !self.running {
            self.refresh_svd_value();
        }
    }

    pub fn cycle_speed(&mut self) {
        self.speed = self.speed.cycle();
        if let Some(host) = &self.host {
            host.set_async_speed(self.speed);
        }
    }

    pub fn should_trace_mmio(&self) -> bool {
        !self.settings.right_collapsed && self.right_tab == RightTab::Svd
    }

    fn sync_mmio_trace(&mut self) {
        let trace = self.should_trace_mmio();
        if let Some(host) = &mut self.host {
            host.set_mmio_trace(trace);
        }
    }

    pub fn toggle_right_sidebar(&mut self) {
        self.settings.right_collapsed = !self.settings.right_collapsed;
        self.persist_settings();
        self.sync_mmio_trace();
    }

    fn persist_settings(&self) {
        let _ = self.settings.save(&self.settings_path);
    }

    fn sync_env_inputs_if_valid(&mut self) {
        let gw = self.env_gw_ip.text.trim();
        if gw.parse::<std::net::Ipv4Addr>().is_ok() {
            self.settings.env.gateway_ip = gw.to_string();
        }
        let lease = self.env_lease_ip.text.trim();
        if lease.parse::<std::net::Ipv4Addr>().is_ok() {
            self.settings.env.lease_ip = lease.to_string();
        }
        if let Ok(prefix) = self.env_subnet_prefix.text.trim().parse::<u8>()
            && (1..=30).contains(&prefix)
        {
            self.settings.env.subnet_prefix = prefix;
        }
        self.settings.env.softap_password = self.env_softap_password.text.trim().to_string();
    }

    pub fn open_gdb_console(&mut self) {
        self.section = Section::Debug;
        self.debug_tab = DebugTab::Overview;
        self.console_tab = ConsoleTab::Gdb;
    }

    pub fn send_gdb_command(&mut self, tx: &mut Tx) {
        let cmd = self.gdb_cmd_input.text.clone();
        self.gdb_cmd_input = TextEdit::new("");
        if cmd.trim().is_empty() {
            return;
        }
        let action = if let Some(host) = &mut self.host {
            self.gdb.exec_console_cmd(&cmd, host, &mut self.running)
        } else {
            self.gdb.log("(gdb) No active target.");
            GdbPollAction::Changed
        };
        self.apply_gdb_action(action, tx);
    }

    fn apply_gdb_action(&mut self, action: GdbPollAction, tx: &mut Tx) {
        match action {
            GdbPollAction::None => {}
            GdbPollAction::Changed => self.sync_caches(),
            GdbPollAction::StartMachine => self.start_machine(tx),
            GdbPollAction::PauseMachine => self.pause_machine(),
            GdbPollAction::ResetMachine => self.stop_and_reset(),
        }
    }

    pub fn start_machine(&mut self, tx: &mut Tx) {
        if self.running {
            return;
        }
        let trace = self.should_trace_mmio();
        let speed = self.speed;
        if let Some(host) = &mut self.host {
            let pc = host.telemetry.pc;
            host.start_async(speed, trace);
            self.running = true;
            self.gdb.log(format!(
                "(gdb) continue (from PC=0x{pc:08X}, {})",
                speed.label()
            ));
            tx.wake_after(FRAME_INTERVAL);
        }
    }

    pub fn pause_machine(&mut self) {
        let was_running = self.running;
        self.running = false;
        if let Some(host) = &mut self.host {
            host.stop_async();
            host.telemetry.stop_label = "PAUSED".to_string();
            if was_running {
                self.gdb.log(format!(
                    "[GDB] Program paused at 0x{:08X} ({} insns, {} us)",
                    host.telemetry.pc, host.telemetry.total_insns, host.telemetry.virtual_time_us
                ));
            }
        }
        self.sync_caches();
    }

    pub fn stop_and_reset(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            host.stop_async();
            match host.reset() {
                Ok(()) => {
                    self.gdb.log(format!(
                        "(gdb) monitor reset -> PC=0x{:08X} SP=0x{:08X}",
                        host.telemetry.pc, host.telemetry.sp
                    ));
                    self.dismiss_toast();
                    self.sync_caches();
                }
                Err(err) => {
                    self.gdb.log(format!("[GDB] Reset error: {err}"));
                    self.show_error(err);
                }
            }
        }
    }

    pub fn select_preset(&mut self, preset: BoardPreset) {
        self.pause_machine();
        self.project_name = format!("{}-demo", preset.soc_name());
        if let Some(h) = &self.host {
            h.release_port_forwards();
        }
        match SimHost::load_preset_with_env(preset, &self.settings.env) {
            Ok(host) => self.install_host(host),
            Err(err) => {
                if let Some(h) = &self.host {
                    h.restore_port_forwards(&self.settings.env);
                }
                self.show_error(err);
            }
        }
    }

    // ── Global Environment (Virtual Wi-Fi & Network) ────────────────────────

    pub fn env_add_ap(&mut self) {
        let ssid = self.env_ap_ssid.text.trim().to_string();
        if ssid.is_empty() {
            self.show_error("AP SSID cannot be empty");
            return;
        }
        let security = if self.env_ap_wpa2 {
            WifiSecuritySetting::Wpa2Psk
        } else {
            WifiSecuritySetting::Open
        };
        let password = self.env_ap_password.text.trim().to_string();
        if security == WifiSecuritySetting::Wpa2Psk && password.len() < 8 {
            self.show_error("WPA2-PSK password must be at least 8 characters");
            return;
        }
        let channel = self
            .env_ap_channel
            .text
            .trim()
            .parse::<u8>()
            .unwrap_or(1)
            .clamp(1, 14);
        let rssi = self
            .env_ap_rssi
            .text
            .trim()
            .parse::<i8>()
            .unwrap_or(-45)
            .clamp(-100, -10);
        self.settings.env.aps.push(WifiApSetting {
            ssid,
            security,
            password,
            channel,
            rssi,
            enabled: true,
        });
        self.env_ap_ssid = TextEdit::new("");
        self.env_ap_password = TextEdit::new("");
        self.sync_env_inputs_if_valid();
        self.persist_settings();
        self.show_info(self.tr_str("已添加热点", "Added virtual AP"));
    }

    pub fn env_toggle_ap(&mut self, idx: usize) {
        if let Some(ap) = self.settings.env.aps.get_mut(idx) {
            ap.enabled = !ap.enabled;
            self.sync_env_inputs_if_valid();
            self.persist_settings();
        }
    }

    pub fn env_toggle_ap_security(&mut self, idx: usize) {
        if let Some(ap) = self.settings.env.aps.get_mut(idx) {
            ap.security = ap.security.toggle();
            self.sync_env_inputs_if_valid();
            self.persist_settings();
        }
    }

    pub fn env_delete_ap(&mut self, idx: usize) {
        if idx < self.settings.env.aps.len() {
            self.settings.env.aps.remove(idx);
            self.sync_env_inputs_if_valid();
            self.persist_settings();
        }
    }

    pub fn env_toggle_nat(&mut self) {
        self.settings.env.enable_internet_nat = !self.settings.env.enable_internet_nat;
        self.sync_env_inputs_if_valid();
        self.persist_settings();
    }

    pub fn env_toggle_softap(&mut self) {
        self.settings.env.join_mcu_softap = !self.settings.env.join_mcu_softap;
        self.sync_env_inputs_if_valid();
        self.persist_settings();
    }

    pub fn env_add_port_forward(&mut self) {
        let Ok(host_port) = self.env_fwd_host.text.trim().parse::<u16>() else {
            self.show_error("Invalid host port");
            return;
        };
        let Ok(mcu_port) = self.env_fwd_mcu.text.trim().parse::<u16>() else {
            self.show_error("Invalid MCU port");
            return;
        };
        if host_port == 0 || mcu_port == 0 {
            self.show_error("Ports must be 1..=65535");
            return;
        }
        self.settings
            .env
            .port_forwards
            .retain(|p| p.host_port != host_port);
        self.settings.env.port_forwards.push(PortForwardSetting {
            host_port,
            mcu_port,
        });
        self.sync_env_inputs_if_valid();
        self.persist_settings();
        self.show_info(format!("127.0.0.1:{host_port} → MCU:{mcu_port}"));
    }

    pub fn env_remove_port_forward(&mut self, idx: usize) {
        if idx < self.settings.env.port_forwards.len() {
            self.settings.env.port_forwards.remove(idx);
            self.sync_env_inputs_if_valid();
            self.persist_settings();
        }
    }

    pub fn env_add_dns_entry(&mut self) {
        let hostname = self.env_dns_host.text.trim().to_string();
        let ip = self.env_dns_ip.text.trim().to_string();
        if hostname.is_empty() || ip.parse::<std::net::Ipv4Addr>().is_err() {
            self.show_error("Invalid DNS hostname or IPv4 address");
            return;
        }
        self.settings
            .env
            .dns_entries
            .retain(|d| d.hostname != hostname);
        self.settings
            .env
            .dns_entries
            .push(DnsEntrySetting { hostname, ip });
        self.env_dns_host = TextEdit::new("");
        self.env_dns_ip = TextEdit::new("");
        self.sync_env_inputs_if_valid();
        self.persist_settings();
        self.show_info(self.tr_str("已添加 DNS 记录", "Added DNS override"));
    }

    pub fn env_remove_dns_entry(&mut self, idx: usize) {
        if idx < self.settings.env.dns_entries.len() {
            self.settings.env.dns_entries.remove(idx);
            self.sync_env_inputs_if_valid();
            self.persist_settings();
        }
    }

    pub fn env_apply_and_save(&mut self) {
        let mut next_env = self.settings.env.clone();
        next_env.gateway_ip = self.env_gw_ip.text.trim().to_string();
        next_env.lease_ip = self.env_lease_ip.text.trim().to_string();
        next_env.softap_password = self.env_softap_password.text.trim().to_string();
        match self.env_subnet_prefix.text.trim().parse::<u8>() {
            Ok(prefix) => next_env.subnet_prefix = prefix,
            Err(_) => {
                self.show_error("Invalid subnet prefix (1..=30)");
                return;
            }
        }
        if let Err(err) = next_env.to_wifi_config() {
            self.show_error(err);
            return;
        }
        self.settings.env = next_env.clone();
        self.persist_settings();
        if let Some(host) = &mut self.host {
            if let Err(err) = host.apply_env_wifi(&next_env) {
                self.show_error(err);
                return;
            }
            self.running = false;
            self.sync_caches();
        }
        self.show_info(self.tr_str("已保存并应用虚拟网络设置", "Saved & applied network env"));
    }

    // ── Network Debug actions ───────────────────────────────────────────────

    pub fn net_force_deauth(&mut self) {
        let sent = if let Some(m) = self.host.as_ref().and_then(|h| h.wifi_medium.as_ref())
            && let Ok(mut w) = m.lock()
        {
            w.force_deauth();
            true
        } else {
            false
        };
        if sent {
            self.show_toast(
                ToastKind::Info,
                self.tr_str("已触发 Deauth", "Deauth Sent"),
                self.tr_str("MCU 将重新关联热点", "MCU will re-associate"),
            );
        }
    }

    pub fn net_toggle_offline(&mut self) {
        let next = if let Some(m) = self.host.as_ref().and_then(|h| h.wifi_medium.as_ref())
            && let Ok(mut w) = m.lock()
        {
            let next = !w.is_offline();
            w.set_offline(next);
            Some(next)
        } else {
            None
        };
        if let Some(offline) = next {
            self.show_toast(
                if offline {
                    ToastKind::Warning
                } else {
                    ToastKind::Success
                },
                if offline {
                    self.tr_str("已模拟断网", "Offline Simulated")
                } else {
                    self.tr_str("网络已恢复", "Network Restored")
                },
                if offline {
                    self.tr_str("已暂停转发所有无线数据帧", "Dropping virtual radio frames")
                } else {
                    self.tr_str("无线链路已恢复转发", "Virtual radio link resumed")
                },
            );
        }
    }

    pub fn net_toggle_capture(&mut self) {
        let next = if let Some(m) = self.host.as_ref().and_then(|h| h.wifi_medium.as_ref())
            && let Ok(mut w) = m.lock()
        {
            let next = !w.is_capturing();
            w.set_capturing(next);
            Some(next)
        } else {
            None
        };
        if let Some(capturing) = next {
            self.show_toast(
                if capturing {
                    ToastKind::Success
                } else {
                    ToastKind::Info
                },
                if capturing {
                    self.tr_str("已开始录制网络包", "Packet Capture Started")
                } else {
                    self.tr_str("已暂停录制网络包", "Packet Capture Paused")
                },
                if capturing {
                    self.tr_str(
                        "新收发的 802.11 帧将记录到抓包缓存",
                        "Recording live 802.11 TX/RX frames",
                    )
                } else {
                    self.tr_str(
                        "当前抓包列表已冻结，可直接导出 PCAP",
                        "Packet log frozen; ready for PCAP export",
                    )
                },
            );
        }
    }

    pub fn net_export_pcap(&mut self) {
        let out_path = repo_root().join("configs/capture.pcap");
        let res = self
            .host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .ok_or_else(|| "No active virtual Wi-Fi interface".to_string())
            .and_then(|m| {
                m.lock()
                    .map_err(|_| "Wi-Fi medium lock poisoned".to_string())?
                    .export_pcap(&out_path)
            });
        match res {
            Ok(count) => {
                self.show_info(format!(
                    "Exported {count} packets -> {}",
                    out_path.display()
                ));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn net_clear_packets(&mut self) {
        if let Some(m) = self.host.as_ref().and_then(|h| h.wifi_medium.as_ref())
            && let Ok(mut w) = m.lock()
        {
            w.clear_packets();
            self.net_selected_seq = None;
        }
    }

    pub fn net_add_port_forward(&mut self) {
        let Ok(host_port) = self.net_fwd_host_input.text.trim().parse::<u16>() else {
            self.show_error("Invalid host port");
            return;
        };
        let Ok(mcu_port) = self.net_fwd_mcu_input.text.trim().parse::<u16>() else {
            self.show_error("Invalid MCU port");
            return;
        };
        let res = self
            .host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .ok_or_else(|| "No active virtual Wi-Fi interface".to_string())
            .and_then(|m| {
                m.lock()
                    .map_err(|_| "Wi-Fi medium lock poisoned".to_string())?
                    .add_port_forward(PortForward {
                        host_port,
                        mcu_port,
                    })
            });
        match res {
            Ok(bound) => self.show_info(format!("127.0.0.1:{bound} → MCU:{mcu_port}")),
            Err(err) => self.show_error(err),
        }
    }

    pub fn net_remove_port_forward(&mut self, host_port: u16) {
        if let Some(m) = self.host.as_ref().and_then(|h| h.wifi_medium.as_ref())
            && let Ok(mut w) = m.lock()
        {
            w.remove_port_forward(host_port);
        }
    }

    pub fn net_send_http_probe(&mut self, tx: &mut Tx) {
        let port = self
            .host
            .as_ref()
            .and_then(|h| h.wifi_medium.as_ref())
            .and_then(|m| m.lock().ok())
            .and_then(|w| w.local_forward_ports().first().copied())
            .or_else(|| self.settings.env.port_forwards.first().map(|p| p.host_port))
            .unwrap_or(18080);

        let raw_path = self.net_probe_path_input.text.trim().to_string();
        let path = if raw_path.is_empty() {
            "/".to_string()
        } else if raw_path.starts_with('/') {
            raw_path
        } else {
            format!("/{raw_path}")
        };

        let slot = Arc::clone(&self.http_probe);
        if let Ok(mut st) = slot.lock() {
            st.loading = true;
            st.status = format!("GET http://127.0.0.1:{port}{path} ...");
            st.body.clear();
        }
        tx.wake_after(Duration::from_millis(50));

        std::thread::spawn(move || {
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            let timeout = Duration::from_secs(2);
            let outcome = TcpStream::connect_timeout(&addr, timeout).and_then(|mut stream| {
                let _ = stream.set_read_timeout(Some(timeout));
                let _ = stream.set_write_timeout(Some(timeout));
                let req = format!("GET {path} HTTP/1.0\r\nHost: esp32\r\n\r\n");
                stream.write_all(req.as_bytes())?;
                let mut buf = Vec::new();
                let mut limited = stream.take(8192);
                let _ = limited.read_to_end(&mut buf)?;
                Ok(String::from_utf8_lossy(&buf).into_owned())
            });
            if let Ok(mut st) = slot.lock() {
                st.loading = false;
                match outcome {
                    Ok(resp) => {
                        let first_line = resp.lines().next().unwrap_or("OK").to_string();
                        st.status = first_line;
                        st.body = resp;
                    }
                    Err(err) => {
                        st.status = format!("ERR: {err}");
                        st.body.clear();
                    }
                }
            }
        });
    }

    const fn tr_str(&self, zh: &'static str, en: &'static str) -> &'static str {
        crate::i18n::tr(self.settings.lang, zh, en)
    }

    // ── SoC JSON management ─────────────────────────────────────────────────

    pub fn open_soc_in_editor(&mut self, soc_name: &str) {
        self.confirm_delete_soc = false;
        let Some(entry) = self.catalog.iter().find(|e| e.name == soc_name).cloned() else {
            return;
        };
        match read_soc_json(&entry.path) {
            Ok(raw) => {
                self.selected_soc_edit_name = entry.name.clone();
                self.soc_name_input = TextEdit::new(entry.name);
                self.soc_family_input = TextEdit::new(entry.family);
                self.soc_json_input = TextEdit::new(raw);
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn import_soc_from_input(&mut self) {
        let raw = self.soc_import_path_input.text.trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.import_soc_path(PathBuf::from(raw));
    }

    pub fn import_soc_path(&mut self, path: PathBuf) {
        let root = repo_root();
        match import_soc_json_file(&root, &path) {
            Ok((name, _family, _dest)) => {
                self.catalog = scan_soc_catalog(&root);
                self.soc_import_path_input = TextEdit::new("");
                self.open_soc_in_editor(&name);
                self.show_info(format!("Imported {name}"));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn save_soc_draft(&mut self) {
        let name = self.soc_name_input.text.clone();
        let family = self.soc_family_input.text.clone();
        let raw = self.soc_json_input.text.clone();
        let root = repo_root();
        match save_soc_json(&root, &family, &name, &raw) {
            Ok(path) => {
                self.catalog = scan_soc_catalog(&root);
                self.selected_soc_edit_name = name.trim().to_string();
                self.confirm_delete_soc = false;
                self.show_info(format!("Saved {}", path.display()));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn delete_selected_soc(&mut self) {
        if self.selected_soc_edit_name.is_empty() {
            return;
        }
        if !self.confirm_delete_soc {
            self.confirm_delete_soc = true;
            return;
        }
        let target = self.selected_soc_edit_name.clone();
        let Some(entry) = self.catalog.iter().find(|e| e.name == target).cloned() else {
            self.confirm_delete_soc = false;
            return;
        };
        match delete_soc_json(&entry.path) {
            Ok(()) => {
                self.catalog = scan_soc_catalog(&repo_root());
                self.selected_soc_edit_name.clear();
                self.confirm_delete_soc = false;
                self.show_info(format!("Deleted {target}.json"));
            }
            Err(err) => self.show_error(err),
        }
    }

    // ── Two-layer Board List & Board Editor ─────────────────────────────────

    pub fn create_new_board(&mut self) {
        let idx = self.boards.len() + 1;
        let name = format!("custom-board-{idx}");
        let mut cfg =
            BoardConfig::default_for("stm32f407", BoardPreset::Stm32f4.fw_rel_path(), false);
        cfg.name = name.clone();
        self.selected_component_id = cfg.peripherals.first().map(|p| p.id);
        self.board_name_input = TextEdit::new(name);
        self.editing_board = Some(cfg);
        self.editing_board_path = None;
        self.open_dropdown = None;
        self.confirm_delete_board = None;
        self.board_subpage = BoardSubPage::Editor;
    }

    pub fn open_board_editor(&mut self, path: &Path) {
        match BoardConfig::load_json(path) {
            Ok(cfg) => {
                self.selected_component_id = cfg.peripherals.first().map(|p| p.id);
                self.board_name_input = TextEdit::new(cfg.name.clone());
                self.editing_board = Some(cfg);
                self.editing_board_path = Some(path.to_path_buf());
                self.open_dropdown = None;
                self.confirm_delete_board = None;
                self.board_subpage = BoardSubPage::Editor;
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn close_board_editor(&mut self) {
        self.board_subpage = BoardSubPage::List;
        self.editing_board = None;
        self.editing_board_path = None;
        self.selected_component_id = None;
        self.open_dropdown = None;
        self.boards = list_boards(&repo_root());
    }

    pub fn save_editing_board(&mut self, exit_after: bool) {
        let Some(mut cfg) = self.editing_board.clone() else {
            return;
        };
        let raw_name = self.board_name_input.text.trim().to_string();
        if raw_name.is_empty() {
            self.show_error("Board name cannot be empty");
            return;
        }
        let safe_name: String = raw_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        cfg.name = safe_name.clone();
        let root = repo_root();
        let dest = root
            .join("configs/boards")
            .join(format!("{safe_name}.json"));
        match cfg.save_json(&dest) {
            Ok(()) => {
                // Remove old file if renamed
                if let Some(old) = &self.editing_board_path
                    && old != &dest
                {
                    let _ = delete_board_file(old);
                }
                self.editing_board = Some(cfg.clone());
                self.editing_board_path = Some(dest.clone());
                self.board_name_input = TextEdit::new(safe_name);
                self.boards = list_boards(&root);
                self.show_info(format!("Saved board {}", dest.display()));
                if exit_after {
                    self.close_board_editor();
                }
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn load_board_for_debug(&mut self, path: &Path) {
        match BoardConfig::load_json(path) {
            Ok(cfg) => {
                let root = repo_root();
                let fw_path = if cfg.firmware.is_empty() {
                    let preset = if cfg.soc.eq_ignore_ascii_case("esp32s3") {
                        BoardPreset::Esp32s3
                    } else if cfg.is_riscv() {
                        BoardPreset::Esp32c3
                    } else {
                        BoardPreset::Stm32f4
                    };
                    root.join(preset.fw_rel_path())
                } else {
                    let p = PathBuf::from(&cfg.firmware);
                    if p.is_absolute() { p } else { root.join(p) }
                };
                self.pause_machine();
                self.project_name = cfg.name.clone();
                if let Some(h) = &self.host {
                    h.release_port_forwards();
                }
                match SimHost::load_custom_with_env(
                    &cfg.soc,
                    &fw_path,
                    cfg.clone(),
                    &self.settings.env,
                ) {
                    Ok(host) => {
                        self.settings.last_board = Some(path.to_string_lossy().into_owned());
                        self.settings.last_firmware = None;
                        self.persist_settings();
                        self.install_host(host);
                        self.section = Section::Debug;
                        self.debug_tab = DebugTab::Overview;
                        self.show_info(format!("Loaded board {}", cfg.name));
                    }
                    Err(err) => {
                        if let Some(h) = &self.host {
                            h.restore_port_forwards(&self.settings.env);
                        }
                        self.show_error(err);
                    }
                }
            }
            Err(err) => self.show_error(err),
        }
    }

    fn try_load_last_board_silent(&mut self) -> bool {
        let Some(raw_path) = self.settings.last_board.clone() else {
            return false;
        };
        let path = PathBuf::from(&raw_path);
        let Ok(cfg) = BoardConfig::load_json(&path) else {
            return false;
        };
        let root = repo_root();
        let override_fw = self
            .settings
            .last_firmware
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.exists());
        let fw_path = if let Some(p) = override_fw {
            p
        } else if cfg.firmware.is_empty() {
            let preset = if cfg.soc.eq_ignore_ascii_case("esp32s3") {
                BoardPreset::Esp32s3
            } else if cfg.is_riscv() {
                BoardPreset::Esp32c3
            } else {
                BoardPreset::Stm32f4
            };
            root.join(preset.fw_rel_path())
        } else {
            let p = PathBuf::from(&cfg.firmware);
            if p.is_absolute() { p } else { root.join(p) }
        };
        let Ok(host) =
            SimHost::load_custom_with_env(&cfg.soc, &fw_path, cfg.clone(), &self.settings.env)
        else {
            return false;
        };
        self.project_name = cfg.name;
        self.install_host(host);
        true
    }

    pub fn delete_board(&mut self, name: &str, path: &Path) {
        if self.confirm_delete_board.as_deref() != Some(name) {
            self.confirm_delete_board = Some(name.to_string());
            return;
        }
        match delete_board_file(path) {
            Ok(()) => {
                self.confirm_delete_board = None;
                self.boards = list_boards(&repo_root());
                self.show_info(format!("Deleted board {name}"));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn set_editor_soc(&mut self, soc: String) {
        if let Some(board) = &mut self.editing_board {
            let was_riscv = board.is_riscv();
            board.soc = soc.clone();
            let now_riscv = board.is_riscv();
            if was_riscv != now_riscv {
                let fw = if now_riscv {
                    BoardPreset::Esp32c3.fw_rel_path()
                } else {
                    BoardPreset::Stm32f4.fw_rel_path()
                };
                let name = board.name.clone();
                let mut rebuilt = BoardConfig::default_for(&soc, fw, now_riscv);
                rebuilt.name = name;
                self.selected_component_id = rebuilt.peripherals.first().map(|p| p.id);
                *board = rebuilt;
            }
        }
    }

    pub fn add_editor_peripheral(&mut self, kind: PeripheralKind) {
        if let Some(board) = &mut self.editing_board {
            let is_riscv = board.is_riscv();
            let id = board.add_peripheral(kind, is_riscv);
            self.selected_component_id = Some(id);
            self.open_dropdown = None;
        }
    }

    pub fn remove_editor_peripheral(&mut self, id: u32) {
        if let Some(board) = &mut self.editing_board {
            board.remove_peripheral(id);
            if self.selected_component_id == Some(id) {
                self.selected_component_id = board.peripherals.first().map(|p| p.id);
            }
            self.open_dropdown = None;
        }
    }

    pub fn move_editor_peripheral(&mut self, id: u32, delta: isize) {
        if let Some(board) = &mut self.editing_board {
            board.move_peripheral(id, delta);
        }
    }

    pub fn select_editor_component(&mut self, id: u32) {
        self.selected_component_id = Some(id);
        self.open_dropdown = None;
    }

    pub fn set_editor_pin(&mut self, id: u32, is_secondary: bool, pin: String) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            if is_secondary {
                p.secondary_pin = Some(pin);
            } else {
                p.pin = Some(pin);
            }
        }
    }

    pub fn set_editor_tertiary_pin(&mut self, id: u32, pin: String) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.tertiary_pin = Some(pin);
        }
    }

    pub fn set_editor_dimensions(&mut self, id: u32, width: u16, height: u16) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.width = width;
            p.height = height;
        }
    }

    pub fn set_editor_bus(&mut self, id: u32, bus: String, pin: String, secondary: Option<String>) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.bus = Some(bus);
            p.pin = Some(pin);
            p.secondary_pin = secondary;
        }
    }

    pub fn set_editor_address(&mut self, id: u32, addr: u8) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.address = Some(addr);
        }
    }

    pub fn set_editor_color(&mut self, id: u32, color: String) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.color = color;
        }
    }

    pub fn set_editor_active_high(&mut self, id: u32, active_high: bool) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.active_high = active_high;
        }
    }

    pub fn set_editor_pull_up(&mut self, id: u32, pull_up: bool) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.pull_up = pull_up;
        }
    }

    pub fn set_editor_baud(&mut self, id: u32, baud: u32) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.baud = baud;
        }
    }

    pub fn set_editor_size_kb(&mut self, id: u32, size_kb: u32) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.size_kb = size_kb;
        }
    }

    pub fn set_editor_xor_mask(&mut self, id: u32, mask: u8) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.xor_mask = mask;
        }
    }

    pub fn set_editor_freq_mhz(&mut self, id: u32, freq_mhz: u32) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.freq_mhz = freq_mhz;
        }
    }

    pub fn set_editor_net_id(&mut self, id: u32, net_id: u8) {
        if let Some(board) = &mut self.editing_board
            && let Some(p) = board.peripherals.iter_mut().find(|x| x.id == id)
        {
            p.net_id = net_id;
        }
    }

    pub fn toggle_editor_probe(&mut self, pin: &str) {
        if let Some(board) = &mut self.editing_board {
            if let Some(idx) = board.probes.iter().position(|p| p == pin) {
                board.probes.remove(idx);
            } else {
                board.probes.push(pin.to_string());
            }
        }
    }

    // ── Project & Firmware ──────────────────────────────────────────────────

    pub fn save_project(&mut self) {
        let Some(host) = &self.host else {
            return;
        };
        let proj = ProjectConfig {
            name: self.project_name.clone(),
            soc: host.soc_name.clone(),
            firmware_path: host.fw_path.to_string_lossy().into_owned(),
            board: host.board.clone(),
            breakpoints: host
                .breakpoints
                .iter()
                .map(|b| SavedBreakpoint {
                    addr: b.addr,
                    label: b.label.clone(),
                })
                .collect(),
            svd_periph: self.selected_svd_periph.clone(),
            svd_reg: self.selected_svd_reg.clone(),
        };
        let path = repo_root()
            .join("configs/projects")
            .join(format!("{}.rsemu.json", self.project_name));
        match proj.save(&path) {
            Ok(()) => {
                self.settings.last_project = Some(path.to_string_lossy().into_owned());
                self.persist_settings();
                self.show_info(format!("已保存工程: {}", self.project_name));
            }
            Err(err) => self.show_error(err),
        }
    }

    fn try_load_last_project_silent(&mut self) -> bool {
        let Some(raw_path) = self.settings.last_project.clone() else {
            return false;
        };
        let path = PathBuf::from(&raw_path);
        let Ok(proj) = ProjectConfig::load(&path) else {
            return false;
        };
        let fw = PathBuf::from(&proj.firmware_path);
        let Ok(mut host) =
            SimHost::load_custom_with_env(&proj.soc, &fw, proj.board, &self.settings.env)
        else {
            return false;
        };
        for bp in proj.breakpoints {
            host.toggle_breakpoint(bp.addr, bp.label);
        }
        self.project_name = proj.name;
        self.install_host(host);
        if !proj.svd_periph.is_empty() {
            self.select_svd_register(&proj.svd_periph, &proj.svd_reg);
        }
        true
    }

    pub fn load_last_project(&mut self) {
        let Some(raw_path) = self.settings.last_project.clone() else {
            self.show_error("No previous project recorded");
            return;
        };
        let path = PathBuf::from(&raw_path);
        match ProjectConfig::load(&path) {
            Ok(proj) => {
                let fw = PathBuf::from(&proj.firmware_path);
                self.pause_machine();
                if let Some(h) = &self.host {
                    h.release_port_forwards();
                }
                match SimHost::load_custom_with_env(&proj.soc, &fw, proj.board, &self.settings.env)
                {
                    Ok(mut host) => {
                        for bp in proj.breakpoints {
                            host.toggle_breakpoint(bp.addr, bp.label);
                        }
                        self.project_name = proj.name;
                        self.install_host(host);
                        if !proj.svd_periph.is_empty() {
                            self.select_svd_register(&proj.svd_periph, &proj.svd_reg);
                        }
                        self.show_info(format!("Loaded project {}", path.display()));
                    }
                    Err(err) => {
                        if let Some(h) = &self.host {
                            h.restore_port_forwards(&self.settings.env);
                        }
                        self.show_error(err);
                    }
                }
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn load_firmware_from_input(&mut self) {
        let raw = self.fw_path_input.text.trim().to_string();
        if !raw.is_empty() {
            self.load_firmware_path(PathBuf::from(raw));
        }
    }

    pub fn load_firmware_path(&mut self, path: PathBuf) {
        let (soc, board) = match &self.host {
            Some(h) => {
                let mut b = h.board.clone();
                b.firmware = path.to_string_lossy().into_owned();
                (h.soc_name.clone(), b)
            }
            None => (
                "stm32f407".to_string(),
                BoardConfig::default_for("stm32f407", &path.to_string_lossy(), false),
            ),
        };
        self.pause_machine();
        if let Some(h) = &self.host {
            h.release_port_forwards();
        }
        match SimHost::load_custom_with_env(&soc, &path, board, &self.settings.env) {
            Ok(next) => {
                self.settings.last_firmware = Some(path.to_string_lossy().into_owned());
                self.persist_settings();
                self.install_host(next);
                self.show_info(format!("Loaded {}", path.display()));
            }
            Err(err) => {
                if let Some(h) = &self.host {
                    h.restore_port_forwards(&self.settings.env);
                }
                self.show_error(err);
            }
        }
    }

    // ── Runtime interaction ─────────────────────────────────────────────────

    pub fn step_once(&mut self, insns: u64) {
        self.pause_machine();
        if let Some(host) = &mut self.host {
            let _ = host.step_batch(insns);
            self.gdb.log(format!(
                "(gdb) stepi {insns} -> PC=0x{:08X} ({})",
                host.telemetry.pc, host.telemetry.stop_label
            ));
            self.sync_caches();
        }
    }

    pub fn run_demo(&mut self) {
        self.pause_machine();
        if let Some(host) = &mut self.host {
            host.set_mmio_trace(true);
            host.run_demo_to_pass();
            self.gdb.log(format!(
                "(gdb) run-to-pass -> {} @ PC=0x{:08X} ({} insns)",
                host.telemetry.stop_label, host.telemetry.pc, host.telemetry.total_insns
            ));
            self.sync_caches();
        }
    }

    pub fn toggle_button_by_id(&mut self, id: u32) {
        if let Some(host) = &mut self.host {
            let cur = host
                .button_states
                .get(&id)
                .copied()
                .unwrap_or(host.button_pressed);
            host.set_button_by_id(id, !cur);
        }
    }

    pub fn rotate_encoder(&mut self, id: u32, delta: i32) {
        if let Some(host) = &mut self.host {
            host.rotate_encoder(id, delta);
            self.sync_caches();
        }
    }

    pub fn press_encoder_sw(&mut self, id: u32) {
        if let Some(host) = &mut self.host {
            host.press_encoder_sw(id);
            self.sync_caches();
        }
    }

    pub fn adjust_adc(&mut self, delta: i32) {
        if let Some(host) = &mut self.host {
            let next = (i32::from(host.adc_value) + delta).clamp(0, 4095) as u16;
            host.set_adc(next);
        }
    }

    pub fn adjust_temp(&mut self, delta: f32) {
        if let Some(host) = &mut self.host {
            let next = host.tmp102_temp_c + delta;
            host.set_temp_c(next);
        }
    }

    pub fn send_uart_input(&mut self) {
        let text = self.uart_input.text.clone();
        if text.is_empty() {
            return;
        }
        if let Some(host) = &mut self.host {
            let mut payload = text.into_bytes();
            payload.push(b'\n');
            host.send_uart_rx(&payload);
        }
        self.uart_input = TextEdit::new("");
    }

    pub fn toggle_probe(&mut self, pin: &str) {
        if let Some(host) = &mut self.host {
            if let Some(idx) = host.board.probes.iter().position(|p| p == pin) {
                host.board.probes.remove(idx);
            } else {
                host.board.probes.push(pin.to_string());
            }
        }
    }

    pub fn toggle_proto_overlay(&mut self) {
        if let Some(host) = &mut self.host {
            host.logic.show_proto_overlay = !host.logic.show_proto_overlay;
        }
    }

    pub fn cycle_trigger(&mut self, pin: &str) {
        if let Some(host) = &mut self.host {
            host.logic.cycle_trigger(pin);
        }
    }

    pub fn toggle_logic_recording(&mut self) {
        let next = self.host.as_mut().map(|host| host.logic.toggle_recording());
        if let Some(recording) = next {
            self.show_toast(
                if recording {
                    ToastKind::Success
                } else {
                    ToastKind::Info
                },
                if recording {
                    self.tr_str("逻辑分析仪已开始录制", "Logic Recording Started")
                } else {
                    self.tr_str("逻辑分析仪已停止录制", "Logic Recording Stopped")
                },
                if recording {
                    self.tr_str("正在采集引脚电平与协议事件", "Capturing pin waveforms")
                } else {
                    self.tr_str(
                        "波形已冻结，可缩放查看或导出 VCD/CSV/JSON",
                        "Waveform frozen; ready to zoom or export",
                    )
                },
            );
        }
    }

    pub fn clear_logic(&mut self) {
        if let Some(host) = &mut self.host {
            host.logic.clear();
        }
    }

    pub fn set_logic_time_scale(&mut self, scale: crate::logic::TimeScale) {
        if let Some(host) = &mut self.host {
            host.logic.set_time_scale(scale);
        }
    }

    pub fn zoom_logic_in(&mut self) {
        if let Some(host) = &mut self.host {
            host.logic.zoom_in();
        }
    }

    pub fn zoom_logic_out(&mut self) {
        if let Some(host) = &mut self.host {
            host.logic.zoom_out();
        }
    }

    pub fn export_logic(&mut self, format: crate::logic::ExportFormat) {
        let res = self
            .host
            .as_ref()
            .ok_or_else(|| "No active target".to_string())
            .and_then(|host| {
                let path = repo_root().join("configs/captures").join(format!(
                    "logic_{}.{}",
                    host.soc_name,
                    format.ext()
                ));
                let count = host.logic.save_export(&path, format, &host.board.probes)?;
                Ok((count, path))
            });
        match res {
            Ok((count, path)) => {
                self.show_info(format!(
                    "Exported {} ({count} samples) -> {}",
                    format.label(),
                    path.display()
                ));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn select_svd_register(&mut self, periph: &str, reg: &str) {
        self.selected_svd_periph = periph.to_string();
        self.selected_svd_reg = reg.to_string();
        self.refresh_svd_value();
    }

    pub fn toggle_svd_bit(&mut self, addr: u64, bit: u8) {
        if let Some(host) = &mut self.host {
            host.toggle_mmio_bit(addr, bit);
            self.sync_caches();
        }
    }

    pub fn set_mem_addr(&mut self, addr: u32) {
        self.mem_view_addr = addr;
        self.mem_addr_input = TextEdit::new(format!("0x{addr:08X}"));
        self.refresh_hexdump();
    }

    pub fn jump_mem_from_input(&mut self) {
        let raw = self.mem_addr_input.text.trim();
        let cleaned = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix("0X"))
            .unwrap_or(raw);
        if let Ok(addr) = u32::from_str_radix(cleaned, 16) {
            self.set_mem_addr(addr);
        } else if let Some(host) = &self.host
            && let Some(sym_addr) = find_symbol_addr(&host.symbols, raw)
        {
            self.set_mem_addr(sym_addr);
        }
    }

    pub fn toggle_breakpoint(&mut self, addr: u32, label: Option<String>) {
        if let Some(host) = &mut self.host {
            let aligned = addr & !1;
            let existed = host.breakpoints.iter().any(|bp| bp.addr == aligned);
            host.toggle_breakpoint(addr, label.clone());
            let sym = label.map(|s| format!(" <{s}>")).unwrap_or_default();
            if existed {
                self.gdb
                    .log(format!("[GDB] Breakpoint removed @ 0x{aligned:08X}{sym}"));
            } else {
                self.gdb
                    .log(format!("[GDB] Breakpoint set @ 0x{aligned:08X}{sym}"));
            }
        }
    }

    fn install_host(&mut self, host: SimHost) {
        self.gdb.log(format!(
            "[SIM] Loaded {} ({}, {} core{}) fw='{}' entry=0x{:08X} syms={}",
            host.soc_name,
            host.arch_tag,
            host.core_count,
            if host.core_count == 1 { "" } else { "s" },
            host.fw_path.display(),
            host.telemetry.pc,
            host.symbols.len(),
        ));
        self.oled_rev = u64::MAX;
        self.tft_rev = u64::MAX;
        self.dismiss_toast();
        self.net_selected_seq = None;
        if !host.has_network && self.debug_tab == DebugTab::Network {
            self.debug_tab = DebugTab::Overview;
        }
        self.mem_view_addr = host.mem_regions.first().map_or(0x0800_0000, |r| r.start);
        self.mem_addr_input = TextEdit::new(format!("0x{:08X}", self.mem_view_addr));
        self.fw_path_input = TextEdit::new(host.fw_path.to_string_lossy().into_owned());

        if let Some(svd) = &host.svd {
            let preferred = svd
                .peripherals
                .iter()
                .find(|p| p.name == "GPIOA" || p.name == "GPIO")
                .or_else(|| svd.peripherals.first());
            if let Some(p) = preferred {
                self.selected_svd_periph = p.name.clone();
                let reg = p
                    .registers
                    .iter()
                    .find(|r| r.name == "ODR" || r.name == "OUT" || r.name == "GPIO_OUT")
                    .or_else(|| p.registers.first());
                self.selected_svd_reg = reg.map(|r| r.name.clone()).unwrap_or_default();
            }
        } else {
            self.selected_svd_periph.clear();
            self.selected_svd_reg.clear();
        }

        self.host = Some(host);
        self.sync_caches();
    }

    fn sync_caches(&mut self) {
        self.sync_display_pixels();
        if !self.running {
            if self.should_trace_mmio() {
                self.refresh_svd_value();
            }
            if self.debug_tab == DebugTab::Debugger {
                self.refresh_hexdump();
            }
        }
    }

    fn sync_display_pixels(&mut self) {
        if let Some(host) = &self.host {
            if host.telemetry.oled_rev != self.oled_rev {
                self.oled_rev = host.telemetry.oled_rev;
                self.oled_pixels
                    .set(OLED_WIDTH, OLED_HEIGHT, host.telemetry.oled_rgba.clone());
            }
            if host.telemetry.tft_rev != self.tft_rev {
                self.tft_rev = host.telemetry.tft_rev;
                self.tft_pixels.set(
                    host.telemetry.tft_width,
                    host.telemetry.tft_height,
                    host.telemetry.tft_rgba.clone(),
                );
            }
        }
    }

    fn refresh_svd_value(&mut self) {
        let addr = self.host.as_ref().and_then(|h| {
            let svd = h.svd.as_ref()?;
            let p = svd
                .peripherals
                .iter()
                .find(|p| p.name == self.selected_svd_periph)?;
            let r = p
                .registers
                .iter()
                .find(|r| r.name == self.selected_svd_reg)?;
            Some(r.address)
        });
        if let Some(addr) = addr
            && let Some(host) = &mut self.host
        {
            self.cached_svd_val = host.read_mmio_u32(addr).unwrap_or(0);
        }
    }

    fn refresh_hexdump(&mut self) {
        if let Some(host) = &mut self.host {
            self.cached_hexdump = host.read_hexdump(self.mem_view_addr, 128);
        }
    }

    pub fn dismiss_toast(&mut self) {
        self.toast = None;
    }

    pub fn show_toast(
        &mut self,
        kind: ToastKind,
        title: impl Into<String>,
        msg: impl Into<String>,
    ) {
        let ttl = match kind {
            ToastKind::Error => Duration::from_millis(4500),
            ToastKind::Warning => Duration::from_millis(3800),
            ToastKind::Success | ToastKind::Info => Duration::from_millis(3200),
        };
        self.toast = Some(ToastNotice {
            kind,
            title: title.into(),
            message: msg.into(),
            until: Instant::now() + ttl,
        });
    }

    fn show_info(&mut self, msg: impl Into<String>) {
        let title = if self.settings.lang == Language::Zh {
            "保存成功"
        } else {
            "Success"
        };
        self.show_toast(ToastKind::Success, title, msg);
    }

    fn show_error(&mut self, msg: impl Into<String>) {
        let title = if self.settings.lang == Language::Zh {
            "操作失败"
        } else {
            "Error"
        };
        self.show_toast(ToastKind::Error, title, msg);
    }
}

fn poll(s: &mut AppState, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // Auto-dismiss floating toast after its timer expires.
    if let Some(deadline) = s.toast.as_ref().map(|t| t.until) {
        let now = Instant::now();
        if now >= deadline {
            s.dismiss_toast();
            changed = true;
        } else {
            let rem = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(200));
            tx.wake_after(rem);
        }
    }

    // Wake while background HTTP GET probe is in flight so responses appear immediately.
    if s.http_probe.lock().is_ok_and(|st| st.loading) {
        tx.wake_after(Duration::from_millis(50));
        changed = true;
    }

    // Poll non-blocking remote GDB RSP server (if listening).
    if s.gdb.is_listening() {
        let action = if let Some(host) = &mut s.host {
            s.gdb.poll_remote(host, &mut s.running)
        } else {
            GdbPollAction::None
        };
        if action != GdbPollAction::None {
            s.apply_gdb_action(action, tx);
            changed = true;
        }
        tx.wake_after(if s.gdb.is_connected() || s.running {
            FRAME_INTERVAL
        } else {
            Duration::from_millis(80)
        });
    }

    if !s.running {
        return changed;
    }
    let Some(host) = &mut s.host else {
        s.running = false;
        return changed;
    };
    let keep = host.poll_async();
    s.sync_display_pixels();
    if keep {
        tx.wake_after(FRAME_INTERVAL);
    } else {
        s.running = false;
        if let Some(h) = &s.host {
            s.gdb.notify_stopped(
                &h.telemetry.stop_label,
                h.telemetry.pc,
                h.telemetry.active_symbol.as_deref(),
                h.telemetry.fault.as_ref().map(|f| f.message.as_str()),
            );
        }
        s.sync_caches();
    }
    true
}

fn scene_overview(s: &mut AppState) {
    s.settings.theme = ThemeMode::Dark;
    s.settings.lang = Language::Zh;
    s.settings.left_collapsed = false;
    s.settings.right_collapsed = false;
    s.section = Section::Debug;
    s.debug_tab = DebugTab::Overview;
    s.right_tab = RightTab::Svd;
    s.run_demo();
}

fn scene_debugger(s: &mut AppState) {
    s.settings.theme = ThemeMode::Dark;
    s.settings.lang = Language::Zh;
    s.settings.left_collapsed = false;
    s.settings.right_collapsed = false;
    s.section = Section::Debug;
    s.run_demo();
    s.set_debug_tab_debugger();
}

fn scene_soc_light(s: &mut AppState) {
    s.settings.theme = ThemeMode::Light;
    s.settings.lang = Language::Zh;
    s.settings.left_collapsed = false;
    s.section = Section::Soc;
}

fn scene_board_list(s: &mut AppState) {
    s.settings.theme = ThemeMode::Dark;
    s.settings.lang = Language::Zh;
    s.settings.left_collapsed = false;
    s.set_section(Section::Board);
    s.board_subpage = BoardSubPage::List;
}

fn scene_board_editor(s: &mut AppState) {
    s.settings.theme = ThemeMode::Dark;
    s.settings.lang = Language::Zh;
    s.settings.left_collapsed = false;
    s.set_section(Section::Board);
    if let Some(first) = s.boards.first().cloned() {
        s.open_board_editor(&first.path);
    } else {
        s.create_new_board();
    }
    // Open the I2C address dropdown on the selected OLED component to showcase real dropdowns.
    if let Some(id) = s.selected_component_id {
        s.open_dropdown = Some(format!("oled-addr-{id}"));
    }
}

fn scene_settings_light_en(s: &mut AppState) {
    s.settings.theme = ThemeMode::Light;
    s.settings.lang = Language::En;
    s.section = Section::Settings;
}

fn scene_easy_ui_c6(s: &mut AppState) {
    s.settings.theme = ThemeMode::Dark;
    s.settings.lang = Language::Zh;
    s.settings.left_collapsed = false;
    s.settings.right_collapsed = false;
    let board_path = repo_root().join("configs/boards/esp32c6-tft-encoder.json");
    if let Ok(mut cfg) = BoardConfig::load_json(&board_path) {
        let fw_path = std::env::var("RSEMU_EASY_UI_ELF")
            .map(PathBuf::from)
            .unwrap_or_else(|_| repo_root().join(&cfg.firmware));
        if fw_path.exists() {
            cfg.firmware = fw_path.to_string_lossy().into_owned();
            let soc = cfg.soc.clone();
            if let Ok(mut host) = SimHost::load_custom(&soc, &fw_path, cfg) {
                host.step_virtual_ms(280);
                s.project_name = "easy-ui-c6".to_string();
                s.install_host(host);
                s.section = Section::Debug;
                s.debug_tab = DebugTab::Overview;
            }
        }
    }
}

fn scene_easy_ui_c6_interact(s: &mut AppState) {
    scene_easy_ui_c6(s);
    // Press encoder SW on "设备设置 →" to navigate into Settings page, then rotate CW +1.
    s.press_encoder_sw(2);
    s.rotate_encoder(2, 1);
}

fn scene_easy_ui_c6_wave(s: &mut AppState) {
    scene_easy_ui_c6_interact(s);
    s.set_debug_tab_debugger();
    s.show_info("已保存工程: esp32c6-tft-encoder");
}

fn main() {
    rune::run(AppSpec::<AppState> {
        min_size: Some((960.0, 640.0)),
        poll: Some(poll),
        scenes: &[
            ("overview", scene_overview),
            ("debugger", scene_debugger),
            ("soc-light", scene_soc_light),
            ("board-list", scene_board_list),
            ("board-editor", scene_board_editor),
            ("settings-light", scene_settings_light_en),
            ("easy-ui-c6", scene_easy_ui_c6),
            ("easy-ui-c6-interact", scene_easy_ui_c6_interact),
            ("easy-ui-c6-wave", scene_easy_ui_c6_wave),
        ],
        ..AppSpec::new(
            "rsemu — Hardware Workbench",
            (1280.0, 760.0),
            AppState::new,
            view::view,
        )
    });
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
