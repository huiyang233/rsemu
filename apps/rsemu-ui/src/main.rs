//! `rsemu-ui`: Rune hardware workbench (`SoC` JSON manager, 2-layer `Board` composer with
//! per-component visual cards & real dropdowns, `Debug` dual-tab IDE with live SVD MMIO heatmap,
//! SVG transport icons, collapsible rails, Dark/Light & Zh/En).

#![forbid(unsafe_code)]

mod board;
mod catalog;
mod components;
mod elf_info;
mod i18n;
mod icons;
mod logic;
mod project;
mod settings;
mod sim_host;
mod sim_worker;
mod view;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{AppSpec, Pixels, TextEdit, Tx};

use crate::board::{BoardConfig, BoardListItem, PeripheralKind, delete_board_file, list_boards};
use crate::catalog::{
    SocEntry, delete_soc_json, import_soc_json_file, read_soc_json, save_soc_json, scan_soc_catalog,
};
use crate::elf_info::find_symbol_addr;
use crate::i18n::Language;
use crate::project::{ProjectConfig, SavedBreakpoint};
use crate::settings::{CpuEngineChoice, ThemeMode, UiSettings};
use crate::sim_host::{BoardPreset, OLED_HEIGHT, OLED_WIDTH, SimHost, SpeedMode, repo_root};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    Soc,
    Board,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightTab {
    #[default]
    Svd,
    Regs,
}

pub struct AppState {
    pub section: Section,
    pub board_subpage: BoardSubPage,
    pub debug_tab: DebugTab,
    pub right_tab: RightTab,
    pub settings: UiSettings,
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
    pub status_banner: Option<String>,
    pub banner_is_error: bool,
    pub toast_until: Option<Instant>,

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
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        let root = repo_root();
        let settings = UiSettings::load(&root.join("configs/ui_settings.json"));
        let catalog = scan_soc_catalog(&root);
        let boards = list_boards(&root);
        let mut s = Self {
            section: Section::Debug,
            board_subpage: BoardSubPage::List,
            debug_tab: DebugTab::Overview,
            right_tab: RightTab::Svd,
            settings,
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
            status_banner: None,
            banner_is_error: false,
            toast_until: None,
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
        };
        // Automatically restore the last saved project if it still exists on disk.
        let restored = s
            .settings
            .last_project
            .as_deref()
            .is_some_and(|p| Path::new(p).exists())
            && s.try_load_last_project_silent();
        if !restored {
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

    pub fn set_engine(&mut self, engine: CpuEngineChoice) {
        if self.settings.engine == engine {
            return;
        }
        self.settings.engine = engine;
        self.persist_settings();
        self.reload_current_with_engine();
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

    fn reload_current_with_engine(&mut self) {
        self.pause_machine();
        let Some(host) = &self.host else {
            return;
        };
        let soc = host.soc_name.clone();
        let fw = host.fw_path.clone();
        let board = host.board.clone();
        match SimHost::load_custom(&soc, &fw, board, self.settings.engine.to_soc_engine()) {
            Ok(next) => {
                self.install_host(next);
                self.show_info(format!(
                    "Switched CPU backend to {}",
                    self.settings.engine.label()
                ));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn toggle_right_sidebar(&mut self) {
        self.settings.right_collapsed = !self.settings.right_collapsed;
        self.persist_settings();
        self.sync_mmio_trace();
    }

    fn persist_settings(&self) {
        let _ = self
            .settings
            .save(&repo_root().join("configs/ui_settings.json"));
    }

    pub fn start_machine(&mut self, tx: &mut Tx) {
        if self.running {
            return;
        }
        let trace = self.should_trace_mmio();
        let speed = self.speed;
        if let Some(host) = &mut self.host {
            host.start_async(speed, trace);
            self.running = true;
            tx.wake_after(FRAME_INTERVAL);
        }
    }

    pub fn pause_machine(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            host.stop_async();
            host.telemetry.stop_label = "PAUSED".to_string();
        }
        self.sync_caches();
    }

    pub fn stop_and_reset(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            host.stop_async();
            match host.reset() {
                Ok(()) => {
                    self.status_banner = None;
                    self.sync_caches();
                }
                Err(err) => self.show_error(err),
            }
        }
    }

    pub fn select_preset(&mut self, preset: BoardPreset) {
        self.pause_machine();
        self.project_name = format!("{}-demo", preset.soc_name());
        match SimHost::load_preset(preset, self.settings.engine.to_soc_engine()) {
            Ok(host) => self.install_host(host),
            Err(err) => self.show_error(err),
        }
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
                    let preset = if cfg.is_riscv() {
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
                match SimHost::load_custom(
                    &cfg.soc,
                    &fw_path,
                    cfg.clone(),
                    self.settings.engine.to_soc_engine(),
                ) {
                    Ok(host) => {
                        self.install_host(host);
                        self.section = Section::Debug;
                        self.debug_tab = DebugTab::Overview;
                        self.show_info(format!("Loaded board {}", cfg.name));
                    }
                    Err(err) => self.show_error(err),
                }
            }
            Err(err) => self.show_error(err),
        }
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
        let Ok(mut host) = SimHost::load_custom(
            &proj.soc,
            &fw,
            proj.board,
            self.settings.engine.to_soc_engine(),
        ) else {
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
                match SimHost::load_custom(
                    &proj.soc,
                    &fw,
                    proj.board,
                    self.settings.engine.to_soc_engine(),
                ) {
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
                    Err(err) => self.show_error(err),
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
        match SimHost::load_custom(&soc, &path, board, self.settings.engine.to_soc_engine()) {
            Ok(next) => {
                self.install_host(next);
                self.show_info(format!("Loaded {}", path.display()));
            }
            Err(err) => self.show_error(err),
        }
    }

    // ── Runtime interaction ─────────────────────────────────────────────────

    pub fn step_once(&mut self, insns: u64) {
        self.pause_machine();
        if let Some(host) = &mut self.host {
            let _ = host.step_batch(insns);
            self.sync_caches();
        }
    }

    pub fn run_demo(&mut self) {
        self.pause_machine();
        if let Some(host) = &mut self.host {
            host.set_mmio_trace(true);
            host.run_demo_to_pass();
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
            host.toggle_breakpoint(addr, label);
        }
    }

    fn install_host(&mut self, host: SimHost) {
        self.oled_rev = u64::MAX;
        self.tft_rev = u64::MAX;
        self.status_banner = None;
        self.banner_is_error = false;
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
        self.status_banner = None;
        self.toast_until = None;
    }

    fn show_info(&mut self, msg: impl Into<String>) {
        self.status_banner = Some(msg.into());
        self.banner_is_error = false;
        self.toast_until = Some(Instant::now() + Duration::from_millis(3200));
    }

    fn show_error(&mut self, msg: impl Into<String>) {
        self.status_banner = Some(msg.into());
        self.banner_is_error = true;
        self.toast_until = Some(Instant::now() + Duration::from_millis(4500));
    }
}

fn poll(s: &mut AppState, _now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // Auto-dismiss floating toast after its timer expires.
    if let Some(deadline) = s.toast_until {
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
            if let Ok(mut host) =
                SimHost::load_custom(&soc, &fw_path, cfg, s.settings.engine.to_soc_engine())
            {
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
