//! `rsemu-ui`: P2-standard Rune hardware workbench wired directly to `rsemu-soc` (`CpuEngine::Interp`).
//!
//! Run interactively with `cargo run -p rsemu-ui`, or headlessly with:
//! `cargo run -p rsemu-ui -- --snap out.png --scene demo --settle --size 1280x760 --scale 2`

#![forbid(unsafe_code)]

mod board;
mod catalog;
mod elf_info;
mod logic;
mod sim_host;
mod view;

use std::path::PathBuf;
use std::time::Duration;

use rune::{AppSpec, Pixels, TextEdit, Tx};

use crate::board::{BoardConfig, PeripheralKind, cycle_bus, cycle_pin};
use crate::catalog::{SocEntry, scan_soc_catalog};
use crate::elf_info::find_symbol_addr;
use crate::sim_host::{BoardPreset, OLED_HEIGHT, OLED_WIDTH, SimHost, SpeedMode, repo_root};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Workbench,
    Peripherals,
    Debug,
    Logic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SideTab {
    #[default]
    Project,
    SocSearch,
    SvdTree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BottomTab {
    #[default]
    Uart,
    Bus,
    Breakpoints,
}

pub struct AppState {
    pub mode: ViewMode,
    pub side_tab: SideTab,
    pub bottom_tab: BottomTab,
    pub speed: SpeedMode,
    pub running: bool,
    pub host: Option<SimHost>,
    pub catalog: Vec<SocEntry>,
    pub oled_pixels: Pixels,
    oled_rev: u64,
    pub status_banner: Option<String>,
    pub banner_is_error: bool,

    // Text inputs
    pub uart_input: TextEdit,
    pub fw_path_input: TextEdit,
    pub soc_search_input: TextEdit,
    pub mem_addr_input: TextEdit,
    pub bp_input: TextEdit,

    // Cached inspector / debugger state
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
        let catalog = scan_soc_catalog(&repo_root());
        let mut s = Self {
            mode: ViewMode::Workbench,
            side_tab: SideTab::Project,
            bottom_tab: BottomTab::Uart,
            speed: SpeedMode::RealTime,
            running: false,
            host: None,
            catalog,
            oled_pixels: Pixels::new(),
            oled_rev: 0,
            status_banner: None,
            banner_is_error: false,
            uart_input: TextEdit::new(""),
            fw_path_input: TextEdit::new(""),
            soc_search_input: TextEdit::new(""),
            mem_addr_input: TextEdit::new(""),
            bp_input: TextEdit::new(""),
            selected_svd_periph: String::new(),
            selected_svd_reg: String::new(),
            cached_svd_val: 0,
            mem_view_addr: 0x0800_0000,
            cached_hexdump: String::new(),
        };
        s.select_preset(BoardPreset::Stm32f4);
        s
    }

    pub fn select_preset(&mut self, preset: BoardPreset) {
        self.running = false;
        match SimHost::load_preset(preset) {
            Ok(host) => self.install_host(host),
            Err(err) => self.show_error(err),
        }
    }

    pub fn select_soc_by_name(&mut self, soc_name: &str) {
        let Some(host) = &self.host else {
            return;
        };
        let fw = host.fw_path.clone();
        let is_riscv = self
            .catalog
            .iter()
            .find(|e| e.name == soc_name)
            .is_some_and(|e| e.is_riscv);
        let board = BoardConfig::default_for(soc_name, &fw.to_string_lossy(), is_riscv);
        self.running = false;
        match SimHost::load_custom(soc_name, &fw, board) {
            Ok(next) => {
                self.install_host(next);
                self.show_info(format!("Switched SoC to {soc_name}"));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn load_firmware_from_input(&mut self) {
        let raw = self.fw_path_input.text.trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.load_firmware_path(PathBuf::from(raw));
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
        self.running = false;
        match SimHost::load_custom(&soc, &path, board) {
            Ok(next) => {
                self.install_host(next);
                self.show_info(format!("Loaded {}", path.display()));
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn reload_with_current_board(&mut self) {
        let Some(host) = &self.host else {
            return;
        };
        let soc = host.soc_name.clone();
        let fw = host.fw_path.clone();
        let board = host.board.clone();
        match SimHost::load_custom(&soc, &fw, board) {
            Ok(next) => {
                self.install_host(next);
                self.show_info("Reloaded board bindings");
            }
            Err(err) => self.show_error(err),
        }
    }

    pub fn save_board_json(&mut self) {
        let Some(host) = &self.host else {
            return;
        };
        let path = repo_root()
            .join("configs/boards")
            .join(format!("{}.json", host.board.name));
        match host.board.save_json(&path) {
            Ok(()) => self.show_info(format!("Saved board config to {}", path.display())),
            Err(err) => self.show_error(err),
        }
    }

    pub fn step_once(&mut self, insns: u64) {
        if let Some(host) = &mut self.host {
            let _ = host.step_batch(insns);
            self.sync_caches();
        }
    }

    pub fn run_demo(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            host.run_demo_to_pass();
            self.sync_caches();
        }
    }

    pub fn reset_machine(&mut self) {
        self.running = false;
        if let Some(host) = &mut self.host {
            match host.reset() {
                Ok(()) => {
                    self.status_banner = None;
                    self.sync_caches();
                }
                Err(err) => self.show_error(err),
            }
        }
    }

    pub fn toggle_button(&mut self) {
        if let Some(host) = &mut self.host {
            let next = !host.button_pressed;
            host.set_button(next);
        }
    }

    pub fn adjust_adc(&mut self, delta: i32) {
        if let Some(host) = &mut self.host {
            let next = (i32::from(host.adc_value) + delta).clamp(0, 4095) as u16;
            host.set_adc(next);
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

    pub fn add_peripheral(&mut self, kind: PeripheralKind) {
        if let Some(host) = &mut self.host {
            host.board.add_peripheral(kind, host.is_riscv);
        }
    }

    pub fn remove_peripheral(&mut self, id: u32) {
        if let Some(host) = &mut self.host {
            host.board.remove_peripheral(id);
        }
    }

    pub fn cycle_peripheral_pin(&mut self, id: u32) {
        if let Some(host) = &mut self.host {
            let is_riscv = host.is_riscv;
            if let Some(p) = host.board.peripherals.iter_mut().find(|x| x.id == id) {
                p.pin = Some(cycle_pin(p.pin.as_deref(), is_riscv));
            }
        }
    }

    pub fn cycle_peripheral_bus(&mut self, id: u32) {
        if let Some(host) = &mut self.host {
            let is_riscv = host.is_riscv;
            if let Some(p) = host.board.peripherals.iter_mut().find(|x| x.id == id) {
                cycle_bus(p, is_riscv);
            }
        }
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

    pub fn set_mode_debug(&mut self) {
        self.mode = ViewMode::Debug;
        self.refresh_hexdump();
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

    pub fn add_bp_from_input(&mut self) {
        let raw = self.bp_input.text.trim().to_string();
        if raw.is_empty() {
            return;
        }
        let cleaned = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix("0X"))
            .unwrap_or(&raw);
        if let Ok(addr) = u32::from_str_radix(cleaned, 16) {
            self.toggle_breakpoint(addr, None);
            self.bp_input = TextEdit::new("");
        } else if let Some(host) = &mut self.host
            && let Some(addr) = find_symbol_addr(&host.symbols, &raw)
        {
            host.toggle_breakpoint(addr, Some(raw));
            self.bp_input = TextEdit::new("");
        }
    }

    fn install_host(&mut self, host: SimHost) {
        self.oled_rev = u64::MAX;
        self.status_banner = None;
        self.banner_is_error = false;
        self.mem_view_addr = host.mem_regions.first().map_or(0x0800_0000, |r| r.start);
        self.mem_addr_input = TextEdit::new(format!("0x{:08X}", self.mem_view_addr));
        self.fw_path_input = TextEdit::new(host.fw_path.to_string_lossy().into_owned());

        // Default SVD selection to GPIOA (STM32) or GPIO (ESP32) -> ODR/OUT register.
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
        if let Some(host) = &self.host
            && host.telemetry.oled_rev != self.oled_rev
        {
            self.oled_rev = host.telemetry.oled_rev;
            self.oled_pixels
                .set(OLED_WIDTH, OLED_HEIGHT, host.telemetry.oled_rgba.clone());
        }
        self.refresh_svd_value();
        self.refresh_hexdump();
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

    fn show_info(&mut self, msg: impl Into<String>) {
        self.status_banner = Some(msg.into());
        self.banner_is_error = false;
    }

    fn show_error(&mut self, msg: impl Into<String>) {
        self.status_banner = Some(msg.into());
        self.banner_is_error = true;
    }
}

fn poll(s: &mut AppState, _now: f64, tx: &mut Tx) -> bool {
    if !s.running {
        return false;
    }
    let Some(host) = &mut s.host else {
        s.running = false;
        return false;
    };
    let keep = host.step_batch(s.speed.batch_insns());
    s.sync_caches();
    if keep {
        tx.wake_after(FRAME_INTERVAL);
    } else {
        s.running = false;
    }
    true
}

fn scene_demo(s: &mut AppState) {
    s.select_preset(BoardPreset::Stm32f4);
    s.mode = ViewMode::Workbench;
    s.run_demo();
}

fn scene_peripherals(s: &mut AppState) {
    s.select_preset(BoardPreset::Stm32f4);
    s.mode = ViewMode::Peripherals;
    s.run_demo();
}

fn scene_debug(s: &mut AppState) {
    s.select_preset(BoardPreset::Stm32f4);
    s.run_demo();
    s.set_mode_debug();
}

fn scene_logic(s: &mut AppState) {
    s.select_preset(BoardPreset::Stm32f4);
    s.run_demo();
    s.mode = ViewMode::Logic;
}

fn main() {
    rune::run(AppSpec::<AppState> {
        min_size: Some((960.0, 640.0)),
        poll: Some(poll),
        scenes: &[
            ("demo", scene_demo),
            ("peripherals", scene_peripherals),
            ("debug", scene_debug),
            ("logic", scene_logic),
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
