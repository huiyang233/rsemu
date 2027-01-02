//! Emulator session host wrapping `rsemu-soc` (`CpuEngine::Interp`) for `rsemu-ui`.
//!
//! Provides declarative board wiring, full core register snapshots with change tracking,
//! live SVD MMIO read/write, memory hexdump, ELF symbol resolution, breakpoints, fault
//! diagnostics, timestamped bus packet capture, and logic analyzer sampling.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, FirmwareLoader, FrameUpdate, GpioListener, I2cSlave, MmioAccessEntry, SimMachine,
    SpiSlave, StopReason, UartDevice, WifiMedium, WifiRxFrame,
};
use rsemu_net::{VirtualWifiMedium, WifiConfig};
use rsemu_peripherals::ssd1306::Ssd1306I2c;
use rsemu_peripherals::{
    Nrf24Config, Nrf24l01, PinMapping, RfMedium, RfMediumConfig, SharedDevice, St7789, Sx1262,
    Sx1262Config, Sx1280, Sx1280Config, TransparentRadio, TransparentRadioConfig,
};
use rsemu_soc::schema::parse_u64_addr;
use rsemu_soc::{BoardDevices, BoardHandles, CpuEngine, SocArchConfig, SocBuilder};
use rsemu_svd::{SvdDevice, parse_svd};

use crate::board::{BoardConfig, PeripheralBinding, PeripheralKind};
use crate::catalog::resolve_soc_path;
use crate::elf_info::{
    DisasmLine, ElfSymbol, disassemble_window, load_elf_symbols, resolve_symbol,
};
use crate::logic::LogicAnalyzer;
use crate::settings::EnvironmentSettings;
use crate::sim_worker::{SimWorker, TimedGpioPulse, WorkerCmd};

pub const OLED_WIDTH: u32 = 128;
pub const OLED_HEIGHT: u32 = 64;

/// Simulation pacing speed preset selectable from the top transport bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpeedMode {
    Slow,
    #[default]
    RealTime,
    Fast,
    Max,
}

impl SpeedMode {
    pub const fn cycle(self) -> Self {
        match self {
            Self::Slow => Self::RealTime,
            Self::RealTime => Self::Fast,
            Self::Fast => Self::Max,
            Self::Max => Self::Slow,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Slow => "0.25×",
            Self::RealTime => "1×",
            Self::Fast => "4×",
            Self::Max => "MAX",
        }
    }

    /// Instruction batch size executed per ~16 ms UI tick.
    pub const fn batch_insns(self) -> u64 {
        match self {
            Self::Slow => 25_000,
            Self::RealTime => 100_000,
            Self::Fast => 400_000,
            Self::Max => 1_000_000,
        }
    }
}

/// Target CPU architecture family active inside `SimHost`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArchKind {
    #[default]
    ArmM,
    Riscv32,
    Xtensa,
}

/// Built-in target presets wired to the official Rust HAL firmware suites in `firmware-tests/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardPreset {
    Stm32f4,
    Stm32f1,
    Stm32g4,
    Esp32c3,
    Esp32c3Wifi,
    Esp32c6,
    Esp32s3,
}

impl BoardPreset {
    pub const ALL: [Self; 7] = [
        Self::Stm32f4,
        Self::Stm32f1,
        Self::Stm32g4,
        Self::Esp32c3,
        Self::Esp32c3Wifi,
        Self::Esp32c6,
        Self::Esp32s3,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Stm32f4 => "STM32F407",
            Self::Stm32f1 => "STM32F103",
            Self::Stm32g4 => "STM32G431",
            Self::Esp32c3 => "ESP32-C3",
            Self::Esp32c3Wifi => "ESP32-C3 Wi-Fi",
            Self::Esp32c6 => "ESP32-C6",
            Self::Esp32s3 => "ESP32-S3",
        }
    }

    pub const fn arch_tag(self) -> &'static str {
        match self {
            Self::Stm32f4 | Self::Stm32g4 => "Cortex-M4",
            Self::Stm32f1 => "Cortex-M3",
            Self::Esp32c3 | Self::Esp32c3Wifi => "RV32IMC",
            Self::Esp32c6 => "RV32IMAC",
            Self::Esp32s3 => "Xtensa LX7×2",
        }
    }

    pub const fn soc_name(self) -> &'static str {
        match self {
            Self::Stm32f4 => "stm32f407",
            Self::Stm32f1 => "stm32f103",
            Self::Stm32g4 => "stm32g431cb",
            Self::Esp32c3 | Self::Esp32c3Wifi => "esp32c3",
            Self::Esp32c6 => "esp32c6",
            Self::Esp32s3 => "esp32s3",
        }
    }

    pub const fn fw_rel_path(self) -> &'static str {
        match self {
            Self::Stm32f4 => {
                "firmware-tests/stm32/hal-stm32f4/target/thumbv7em-none-eabihf/release/hal-stm32f4"
            }
            Self::Stm32f1 => {
                "firmware-tests/stm32/hal-stm32f1/target/thumbv7m-none-eabi/release/hal-stm32f1"
            }
            Self::Stm32g4 => {
                "firmware-tests/stm32/hal-stm32g4/target/thumbv7em-none-eabihf/release/hal-stm32g4"
            }
            Self::Esp32c3 => {
                "firmware-tests/esp32/hal-esp32c3/target/riscv32imc-unknown-none-elf/release/hal-esp32c3"
            }
            Self::Esp32c3Wifi => {
                "firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/web_server"
            }
            Self::Esp32c6 => {
                "firmware-tests/esp32/hal-esp32c6/target/riscv32imac-unknown-none-elf/release/hal-esp32c6"
            }
            Self::Esp32s3 => "firmware-tests/esp32/esp32s3/build/esp32s3_demo.bin",
        }
    }

    pub const fn is_riscv(self) -> bool {
        matches!(self, Self::Esp32c3 | Self::Esp32c3Wifi | Self::Esp32c6)
    }

    pub const fn is_esp32(self) -> bool {
        matches!(
            self,
            Self::Esp32c3 | Self::Esp32c3Wifi | Self::Esp32c6 | Self::Esp32s3
        )
    }
}

/// Timestamped bus capture row displayed in the bottom dock's Bus Capture tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusPacket {
    pub time_us: u64,
    pub bus: String,
    pub dir: String,
    pub data: String,
}

/// One named architectural register entry with change detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegEntry {
    pub name: &'static str,
    pub value: u32,
    pub changed: bool,
}

/// Breakpoint entry checked between instruction steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakpoint {
    pub addr: u32,
    pub label: Option<String>,
    pub enabled: bool,
}

/// Memory region shortcut for the Hex Browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemRegionInfo {
    pub name: String,
    pub start: u32,
    pub size: usize,
}

/// Live MMIO access heat state displayed in the SVD sidebar ("lights up where accessed").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MmioHeat {
    #[default]
    Idle,
    Read,
    Write,
    ReadWrite,
}

impl MmioHeat {
    pub fn from_flags(read: bool, write: bool) -> Self {
        match (read, write) {
            (true, true) => Self::ReadWrite,
            (true, false) => Self::Read,
            (false, true) => Self::Write,
            (false, false) => Self::Idle,
        }
    }
}

/// Diagnostic card displayed when execution hits a fatal fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultDiagnostic {
    pub message: String,
    pub pc: u32,
    pub sp: u32,
    pub symbol: Option<String>,
    pub hint: String,
}

struct SharedWifi(Arc<Mutex<VirtualWifiMedium>>);

impl WifiMedium for SharedWifi {
    fn tx_frame(&mut self, channel: u8, frame: &[u8]) {
        if let Ok(mut m) = self.0.lock() {
            m.tx_frame(channel, frame);
        }
    }

    fn poll_rx(&mut self, now_ps: u64) -> Option<WifiRxFrame> {
        self.0.lock().ok()?.poll_rx(now_ps)
    }

    fn set_channel(&mut self, channel: u8) {
        if let Ok(mut m) = self.0.lock() {
            m.set_channel(channel);
        }
    }

    fn set_mac(&mut self, mac: [u8; 6]) {
        if let Ok(mut m) = self.0.lock() {
            m.set_mac(mac);
        }
    }

    fn reset(&mut self) {
        if let Ok(mut m) = self.0.lock() {
            m.reset();
        }
    }
}

struct CaptureUart {
    tx: Arc<Mutex<Vec<u8>>>,
    rx: Arc<Mutex<VecDeque<u8>>>,
    packets: Arc<Mutex<VecDeque<BusPacket>>>,
    bus_name: String,
}

impl UartDevice for CaptureUart {
    fn on_tx(&mut self, byte: u8) {
        if let Ok(mut tx) = self.tx.lock() {
            tx.push(byte);
        }
        if byte == b'\n' || byte == b'\r' {
            push_packet(
                &self.packets,
                0,
                &self.bus_name,
                "TX",
                &format!("0x{byte:02x} (EOL)"),
            );
        }
    }

    fn poll_rx(&mut self) -> Option<u8> {
        self.rx.lock().ok()?.pop_front()
    }

    fn reset(&mut self) {}
}

struct LoopbackSpi {
    tx: Arc<Mutex<Vec<u8>>>,
    xor_mask: u8,
    packets: Arc<Mutex<VecDeque<BusPacket>>>,
    bus_name: String,
}

impl SpiSlave for LoopbackSpi {
    fn transfer(&mut self, mosi: u8) -> u8 {
        let miso = mosi ^ self.xor_mask;
        if let Ok(mut tx) = self.tx.lock() {
            tx.push(mosi);
        }
        push_packet(
            &self.packets,
            0,
            &self.bus_name,
            "MOSI/MISO",
            &format!("{mosi:02x} -> {miso:02x}"),
        );
        miso
    }

    fn chip_select(&mut self, _active: bool) {}
    fn reset(&mut self) {}
}

struct SharedSsd1306 {
    inner: Arc<Mutex<Ssd1306I2c>>,
    writes: Arc<Mutex<Vec<u8>>>,
    latest_frame: Arc<Mutex<Option<Vec<u32>>>>,
    packets: Arc<Mutex<VecDeque<BusPacket>>>,
    bus_name: String,
    addr: u8,
    txn_bytes: Vec<u8>,
}

impl I2cSlave for SharedSsd1306 {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        self.txn_bytes.clear();
        self.inner
            .lock()
            .is_ok_and(|mut d| I2cSlave::address(&mut *d, addr7, read))
    }

    fn write_byte(&mut self, data: u8) {
        self.txn_bytes.push(data);
        if let Ok(mut w) = self.writes.lock() {
            w.push(data);
        }
        if let Ok(mut d) = self.inner.lock() {
            d.write_byte(data);
        }
    }

    fn read_byte(&mut self) -> u8 {
        self.inner.lock().map_or(0, |mut d| d.read_byte())
    }

    fn stop(&mut self) {
        if !self.txn_bytes.is_empty() {
            let preview = to_hex(&self.txn_bytes[..self.txn_bytes.len().min(12)]);
            let suffix = if self.txn_bytes.len() > 12 {
                format!(" ... ({} B)", self.txn_bytes.len())
            } else {
                String::new()
            };
            push_packet(
                &self.packets,
                0,
                &self.bus_name,
                &format!("W 0x{:02X}", self.addr),
                &format!("{preview}{suffix}"),
            );
            self.txn_bytes.clear();
        }
        if let Ok(mut d) = self.inner.lock() {
            d.stop();
            if let Some(frame) = d.latest_frame()
                && let Ok(mut slot) = self.latest_frame.lock()
            {
                *slot = Some(frame);
            }
        }
    }

    fn reset(&mut self) {
        self.txn_bytes.clear();
        if let Ok(mut d) = self.inner.lock() {
            d.reset();
        }
        if let Ok(mut slot) = self.latest_frame.lock() {
            *slot = None;
        }
    }

    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.inner.lock().ok()?.poll_frame()
    }
}

struct CaptureGpio {
    led_pin: u8,
    led_on: Arc<Mutex<bool>>,
    log: Arc<Mutex<Vec<String>>>,
    packets: Arc<Mutex<VecDeque<BusPacket>>>,
    pin_levels: Arc<Mutex<HashMap<String, bool>>>,
    pin_edges: Arc<Mutex<VecDeque<(String, bool)>>>,
}

impl GpioListener for CaptureGpio {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if pin == self.led_pin
            && let Ok(mut led) = self.led_on.lock()
        {
            *led = high;
        }
        let pin_label = if port.is_ascii_digit() {
            format!("GPIO{pin}")
        } else {
            format!("P{port}{pin}")
        };
        if let Ok(mut map) = self.pin_levels.lock() {
            map.insert(pin_label.clone(), high);
        }
        if let Ok(mut q) = self.pin_edges.lock() {
            q.push_back((pin_label.clone(), high));
            if q.len() > 256 {
                q.pop_front();
            }
        }
        let entry = format!("{pin_label}={}", if high { 1 } else { 0 });
        if let Ok(mut log) = self.log.lock() {
            log.push(entry.clone());
            if log.len() > 32 {
                log.remove(0);
            }
        }
        push_packet(
            &self.packets,
            0,
            "GPIO",
            &pin_label,
            if high { "HIGH" } else { "LOW" },
        );
    }
}

/// Snapshot of emulator registers, bus traffic, and display pixels consumed by the Rune view.
#[derive(Debug, Clone)]
pub struct Telemetry {
    pub pc: u32,
    pub sp: u32,
    pub active_symbol: Option<String>,
    pub core_regs: Vec<RegEntry>,
    pub total_insns: u64,
    pub virtual_time_us: u64,
    pub cpu_hz: u64,
    pub stop_label: String,
    pub led_on: bool,
    pub uart_text: String,
    pub spi_hex: String,
    pub i2c_hex: String,
    pub gpio_log: String,
    pub ssd1306_ready: bool,
    pub oled_bytes_written: usize,
    pub oled_nonzero_bytes: usize,
    pub oled_rgba: Vec<u8>,
    pub oled_rev: u64,
    pub tft_ready: bool,
    pub tft_width: u32,
    pub tft_height: u32,
    pub tft_rgba: Vec<u8>,
    pub tft_rev: u64,
    pub tft_nonzero_pixels: usize,
    pub fault: Option<FaultDiagnostic>,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            pc: 0,
            sp: 0,
            active_symbol: None,
            core_regs: Vec::new(),
            total_insns: 0,
            virtual_time_us: 0,
            cpu_hz: 0,
            stop_label: "READY".to_string(),
            led_on: false,
            uart_text: String::new(),
            spi_hex: String::new(),
            i2c_hex: String::new(),
            gpio_log: String::new(),
            ssd1306_ready: false,
            oled_bytes_written: 0,
            oled_nonzero_bytes: 0,
            oled_rgba: blank_oled_rgba(),
            oled_rev: 0,
            tft_ready: false,
            tft_width: 240,
            tft_height: 320,
            tft_rgba: blank_tft_rgba(240, 320),
            tft_rev: 0,
            tft_nonzero_pixels: 0,
            fault: None,
        }
    }
}

/// Live simulation host owning `SimMachine`, board handles, SVD device, symbols, and captures.
pub struct SimHost {
    pub soc_name: String,
    pub arch_tag: String,
    pub arch: ArchKind,
    pub is_riscv: bool,
    pub core_count: usize,
    pub has_network: bool,
    pub env_settings: EnvironmentSettings,
    pub wifi_medium: Option<Arc<Mutex<VirtualWifiMedium>>>,
    pub rf_medium: Option<RfMedium>,
    pub fw_path: PathBuf,
    pub board: BoardConfig,
    pub svd: Option<SvdDevice>,
    pub symbols: Vec<ElfSymbol>,
    pub mem_regions: Vec<MemRegionInfo>,
    pub breakpoints: Vec<Breakpoint>,
    pub logic: LogicAnalyzer,
    pub bus_packets: Arc<Mutex<VecDeque<BusPacket>>>,
    machine: Option<SimMachine>,
    handles: Arc<BoardHandles>,
    worker: Option<SimWorker>,
    worker_rev: u64,
    uart_tx: Arc<Mutex<Vec<u8>>>,
    uart_rx: Arc<Mutex<VecDeque<u8>>>,
    spi_tx: Arc<Mutex<Vec<u8>>>,
    i2c_writes: Arc<Mutex<Vec<u8>>>,
    ssd1306: Option<Arc<Mutex<Ssd1306I2c>>>,
    oled_latest_frame: Arc<Mutex<Option<Vec<u32>>>>,
    tft: Option<SharedDevice<St7789>>,
    led_on: Arc<Mutex<bool>>,
    gpio_log: Arc<Mutex<Vec<String>>>,
    pin_levels: Arc<Mutex<HashMap<String, bool>>>,
    pin_edges: Arc<Mutex<VecDeque<(String, bool)>>>,
    pub button_pressed: bool,
    pub button_states: HashMap<u32, bool>,
    pub encoder_pos: HashMap<u32, i32>,
    pub adc_value: u16,
    pub tmp102_temp_c: f32,
    prev_regs: Vec<u32>,
    pub telemetry: Telemetry,
}

impl Drop for SimHost {
    fn drop(&mut self) {
        self.stop_async();
    }
}

impl SimHost {
    /// Loads a built-in HAL preset using the pure-Rust `Interp` engine.
    #[allow(dead_code)]
    pub fn load_preset(preset: BoardPreset) -> Result<Self, String> {
        Self::load_preset_with_env(preset, &EnvironmentSettings::default())
    }

    /// Loads a built-in HAL preset with explicit global virtual Wi-Fi environment settings.
    pub fn load_preset_with_env(
        preset: BoardPreset,
        env_settings: &EnvironmentSettings,
    ) -> Result<Self, String> {
        let rel = preset.fw_rel_path();
        let fw_path = if rel.is_empty() {
            PathBuf::new()
        } else {
            repo_root().join(rel)
        };
        let board = BoardConfig::default_for(preset.soc_name(), rel, preset.is_esp32());
        Self::load_custom_with_env(preset.soc_name(), &fw_path, board, env_settings)
    }

    /// Loads any SoC from `configs/soc/` with a user-supplied `.elf`/`.bin` path and board config.
    #[allow(dead_code)]
    pub fn load_custom(soc_name: &str, fw_path: &Path, board: BoardConfig) -> Result<Self, String> {
        Self::load_custom_with_env(soc_name, fw_path, board, &EnvironmentSettings::default())
    }

    /// Loads any SoC from `configs/soc/` with global virtual Wi-Fi environment settings.
    pub fn load_custom_with_env(
        soc_name: &str,
        fw_path: &Path,
        board: BoardConfig,
        env_settings: &EnvironmentSettings,
    ) -> Result<Self, String> {
        let root = repo_root();
        let soc_path = resolve_soc_path(&root, soc_name)?;
        let config = SocBuilder::load_config(&soc_path)?;
        let arch = match config.arch {
            SocArchConfig::ArmM => ArchKind::ArmM,
            SocArchConfig::Riscv32 => ArchKind::Riscv32,
            SocArchConfig::Xtensa => ArchKind::Xtensa,
        };
        let is_riscv = arch == ArchKind::Riscv32;
        let is_esp_style = matches!(arch, ArchKind::Riscv32 | ArchKind::Xtensa);
        let core_count = config.cores.max(1);
        let arch_tag = match arch {
            ArchKind::Xtensa => {
                if core_count >= 2 {
                    "Xtensa LX7×2"
                } else {
                    "Xtensa LX7"
                }
            }
            ArchKind::Riscv32 => {
                if soc_name.contains("c6") {
                    "RV32IMAC"
                } else {
                    "RV32IMC"
                }
            }
            ArchKind::ArmM => {
                if config.cpu_profile.contains("m3") && !config.cpu_profile.contains("m33") {
                    "Cortex-M3"
                } else if config.cpu_profile.contains("m0") {
                    "Cortex-M0+"
                } else {
                    "Cortex-M4"
                }
            }
        }
        .to_string();

        let wifi_periph_name = config
            .peripherals
            .iter()
            .find(|p| p.ip == "esp32.wifi_mac" || p.name == "WIFI_MAC")
            .map(|p| p.name.clone());
        let has_network = wifi_periph_name.is_some();

        let svd_xml = config.svd_file.as_ref().and_then(|file| {
            let p = root.join("configs/svd").join(file);
            std::fs::read_to_string(p).ok()
        });
        let svd = svd_xml.as_deref().and_then(|xml| parse_svd(xml).ok());

        let uart_tx = Arc::new(Mutex::new(Vec::new()));
        let uart_rx = Arc::new(Mutex::new(VecDeque::from(*b"OK")));
        let spi_tx = Arc::new(Mutex::new(Vec::new()));
        let i2c_writes = Arc::new(Mutex::new(Vec::new()));
        let oled_latest_frame = Arc::new(Mutex::new(None));
        let led_on = Arc::new(Mutex::new(false));
        let gpio_log = Arc::new(Mutex::new(Vec::new()));
        let pin_levels = Arc::new(Mutex::new(HashMap::new()));
        let pin_edges = Arc::new(Mutex::new(VecDeque::new()));
        let bus_packets = Arc::new(Mutex::new(VecDeque::new()));

        let mut devices = BoardDevices::default();

        // Wire virtual Wi-Fi medium when the SoC includes `esp32.wifi_mac`.
        let wifi_medium = if let Some(ref mac_name) = wifi_periph_name {
            let mut wifi_cfg = env_settings
                .to_wifi_config()
                .unwrap_or_else(|_| WifiConfig::default());
            let built = VirtualWifiMedium::new(wifi_cfg.clone()).or_else(|err| {
                eprintln!("[rsemu-ui] warn: Wi-Fi port forward bind failed ({err}); retrying without forwards");
                wifi_cfg.port_forwards.clear();
                VirtualWifiMedium::new(wifi_cfg)
                    .or_else(|_| VirtualWifiMedium::new(WifiConfig::default()))
            });
            match built {
                Ok(medium) => {
                    let shared = Arc::new(Mutex::new(medium));
                    devices
                        .wifi
                        .insert(mac_name.clone(), Box::new(SharedWifi(shared.clone())));
                    Some(shared)
                }
                Err(_) => None,
            }
        } else {
            None
        };

        // Wire UART console
        let uart_bus = board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::UartConsole)
            .and_then(|p| p.bus.clone())
            .unwrap_or_else(|| if is_esp_style { "UART0" } else { "USART1" }.to_string());
        devices.uarts.insert(
            uart_bus.clone(),
            Box::new(CaptureUart {
                tx: uart_tx.clone(),
                rx: uart_rx.clone(),
                packets: bus_packets.clone(),
                bus_name: uart_bus,
            }),
        );

        // Wire SPI TFT (ST7789 / ILI9341) if present
        let mut tft_dims = (240u32, 320u32);
        let tft = board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::St7789)
            .map(|tft_cfg| {
                let w = if tft_cfg.width == 0 {
                    240
                } else {
                    tft_cfg.width
                };
                let h = if tft_cfg.height == 0 {
                    320
                } else {
                    tft_cfg.height
                };
                tft_dims = (u32::from(w), u32::from(h));
                let spi_bus = tft_cfg
                    .bus
                    .clone()
                    .unwrap_or_else(|| if is_riscv { "SPI2" } else { "SPI1" }.to_string());
                let cs_map = tft_cfg.pin.as_deref().and_then(parse_pin_mapping);
                let dc_map = tft_cfg
                    .secondary_pin
                    .as_deref()
                    .and_then(parse_pin_mapping)
                    .unwrap_or_else(|| {
                        PinMapping::new(
                            if is_riscv { "0" } else { "B" },
                            if is_riscv { 4 } else { 1 },
                        )
                    });
                let rst_map = tft_cfg.tertiary_pin.as_deref().and_then(parse_pin_mapping);

                let mut display = St7789::with_pins(w, h, cs_map, dc_map, rst_map);
                // ILI9341 240x320 portrait drivers write MADCTL=0x48 (MX+BGR) for upright RGB.
                if h == 320 {
                    display.set_madctl_xor(0x48);
                }
                let shared = SharedDevice::new(display);
                devices.spi_slaves.insert(spi_bus, Box::new(shared.clone()));

                let mut ports: Vec<&'static str> = Vec::new();
                for pin_opt in [&tft_cfg.pin, &tft_cfg.secondary_pin, &tft_cfg.tertiary_pin] {
                    if let Some(pin_name) = pin_opt.as_deref() {
                        let port = PeripheralBinding::gpio_port(pin_name);
                        if !ports.contains(&port) {
                            ports.push(port);
                        }
                    }
                }
                if ports.is_empty() {
                    ports.push(if is_riscv { "GPIO" } else { "GPIOB" });
                }
                for port in ports {
                    devices
                        .gpio_listeners
                        .entry(port.to_string())
                        .or_default()
                        .push((None, Box::new(shared.clone())));
                }
                shared
            });

        // Wire SPI loopback (only if bus not already occupied by TFT)
        if let Some(spi_cfg) = board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::SpiLoopback)
        {
            let spi_bus = spi_cfg
                .bus
                .clone()
                .unwrap_or_else(|| if is_riscv { "SPI2" } else { "SPI1" }.to_string());
            if !devices.spi_slaves.contains_key(&spi_bus) {
                devices.spi_slaves.insert(
                    spi_bus.clone(),
                    Box::new(LoopbackSpi {
                        tx: spi_tx.clone(),
                        xor_mask: if spi_cfg.xor_mask == 0 {
                            0xFF
                        } else {
                            spi_cfg.xor_mask
                        },
                        packets: bus_packets.clone(),
                        bus_name: spi_bus,
                    }),
                );
            }
        }

        // Wire virtual RF transceivers (nRF24L01+, SX1262, SX1280, TransparentRadio) onto a
        // shared `RfMedium` when present on the board.
        let has_rf = board.peripherals.iter().any(|p| {
            matches!(
                p.kind,
                PeripheralKind::Nrf24l01
                    | PeripheralKind::Sx1262
                    | PeripheralKind::Sx1280
                    | PeripheralKind::TransparentRadio
            )
        });
        let rf_medium = has_rf.then(|| RfMedium::new(RfMediumConfig::default()));
        if let Some(ref medium) = rf_medium {
            for p in &board.peripherals {
                match p.kind {
                    PeripheralKind::Nrf24l01 => {
                        let spi_bus = p
                            .bus
                            .clone()
                            .unwrap_or_else(|| if is_riscv { "SPI2" } else { "SPI1" }.to_string());
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            devices.spi_slaves.entry(spi_bus)
                        {
                            let csn_pin = p.pin.as_deref().and_then(parse_pin_mapping);
                            let ce_pin = p.secondary_pin.as_deref().and_then(parse_pin_mapping);
                            let radio =
                                Nrf24l01::new(medium.clone(), Nrf24Config { ce_pin, csn_pin });
                            e.insert(Box::new(radio.clone()));
                            for pin_opt in [&p.pin, &p.secondary_pin] {
                                if let Some(pin_name) = pin_opt.as_deref() {
                                    let port = PeripheralBinding::gpio_port(pin_name).to_string();
                                    devices
                                        .gpio_listeners
                                        .entry(port)
                                        .or_default()
                                        .push((None, Box::new(radio.clone())));
                                }
                            }
                        }
                    }
                    PeripheralKind::Sx1262 => {
                        let spi_bus = p
                            .bus
                            .clone()
                            .unwrap_or_else(|| if is_riscv { "SPI2" } else { "SPI1" }.to_string());
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            devices.spi_slaves.entry(spi_bus)
                        {
                            let csn_pin = p.pin.as_deref().and_then(parse_pin_mapping);
                            let radio = Sx1262::new(medium.clone(), Sx1262Config { csn_pin });
                            e.insert(Box::new(radio.clone()));
                            if let Some(pin_name) = p.pin.as_deref() {
                                let port = PeripheralBinding::gpio_port(pin_name).to_string();
                                devices
                                    .gpio_listeners
                                    .entry(port)
                                    .or_default()
                                    .push((None, Box::new(radio)));
                            }
                        }
                    }
                    PeripheralKind::Sx1280 => {
                        let spi_bus = p
                            .bus
                            .clone()
                            .unwrap_or_else(|| if is_riscv { "SPI2" } else { "SPI1" }.to_string());
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            devices.spi_slaves.entry(spi_bus)
                        {
                            let csn_pin = p.pin.as_deref().and_then(parse_pin_mapping);
                            let radio = Sx1280::new(medium.clone(), Sx1280Config { csn_pin });
                            e.insert(Box::new(radio.clone()));
                            if let Some(pin_name) = p.pin.as_deref() {
                                let port = PeripheralBinding::gpio_port(pin_name).to_string();
                                devices
                                    .gpio_listeners
                                    .entry(port)
                                    .or_default()
                                    .push((None, Box::new(radio)));
                            }
                        }
                    }
                    PeripheralKind::TransparentRadio => {
                        let bus = p.bus.clone().unwrap_or_else(|| {
                            if is_esp_style { "UART1" } else { "USART2" }.to_string()
                        });
                        devices.uarts.entry(bus).or_insert_with(|| {
                            let freq_hz = u64::from(if p.freq_mhz == 0 { 915 } else { p.freq_mhz })
                                * 1_000_000;
                            let net_id = vec![if p.net_id == 0 { 25 } else { p.net_id }];
                            let air_baud = if p.baud == 0 { 64_000 } else { p.baud };
                            let radio = TransparentRadio::new(
                                medium.clone(),
                                TransparentRadioConfig {
                                    freq_hz,
                                    net_id,
                                    air_baud,
                                },
                            );
                            Box::new(radio)
                        });
                    }
                    _ => {}
                }
            }
        }

        // Wire SSD1306 OLED
        let ssd1306 = board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::Ssd1306)
            .map(|oled_cfg| {
                let i2c_bus = oled_cfg
                    .bus
                    .clone()
                    .unwrap_or_else(|| if is_riscv { "I2C0" } else { "I2C1" }.to_string());
                let addr = oled_cfg.address.unwrap_or(0x3C);
                let disp = Arc::new(Mutex::new(Ssd1306I2c::new(
                    OLED_WIDTH as u16,
                    OLED_HEIGHT as u16,
                    i2c_bus.clone(),
                    addr,
                )));
                devices.i2c_slaves.insert(
                    i2c_bus.clone(),
                    Box::new(SharedSsd1306 {
                        inner: disp.clone(),
                        writes: i2c_writes.clone(),
                        latest_frame: oled_latest_frame.clone(),
                        packets: bus_packets.clone(),
                        bus_name: i2c_bus,
                        addr,
                        txn_bytes: Vec::new(),
                    }),
                );
                disp
            });

        // Wire LED GPIO listener
        let (led_port, led_pin) = board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::Led)
            .and_then(|p| p.pin.as_deref())
            .map(|pin| {
                (
                    PeripheralBinding::gpio_port(pin).to_string(),
                    PeripheralBinding::pin_index(pin).unwrap_or(if is_riscv { 8 } else { 1 }),
                )
            })
            .unwrap_or_else(|| {
                (
                    if is_riscv { "GPIO" } else { "GPIOA" }.to_string(),
                    if is_riscv { 8 } else { 1 },
                )
            });

        // Register GPIO capture listeners on every port referenced by peripherals/probes
        let mut capture_ports: Vec<String> = vec![led_port.clone()];
        for p in &board.peripherals {
            for (pin_name, _) in p.claimed_pins() {
                let port = PeripheralBinding::gpio_port(&pin_name).to_string();
                if !capture_ports.contains(&port) {
                    capture_ports.push(port);
                }
            }
        }
        for pin_name in &board.probes {
            let port = PeripheralBinding::gpio_port(pin_name).to_string();
            if !capture_ports.contains(&port) {
                capture_ports.push(port);
            }
        }
        for port in capture_ports {
            let is_led_port = port == led_port;
            devices.gpio_listeners.entry(port).or_default().push((
                None,
                Box::new(CaptureGpio {
                    led_pin: if is_led_port { led_pin } else { u8::MAX },
                    led_on: led_on.clone(),
                    log: gpio_log.clone(),
                    packets: bus_packets.clone(),
                    pin_levels: pin_levels.clone(),
                    pin_edges: pin_edges.clone(),
                }),
            ));
        }

        let (mut machine, handles) =
            SocBuilder::build_with_engine(&config, svd_xml.as_deref(), devices, CpuEngine::Interp)?;
        machine.address_space_mut().enable_mmio_trace(true);

        let default_load = parse_u64_addr(&config.entry_addr)?;
        let fw_missing = fw_path.as_os_str().is_empty() || !fw_path.exists();
        let symbols = if fw_missing {
            if !fw_path.as_os_str().is_empty() && arch != ArchKind::Xtensa {
                return Err(format!("firmware not found: '{}'", fw_path.display()));
            }
            Vec::new()
        } else {
            let image = FirmwareLoader::load_file(fw_path, default_load)?;
            for seg in image.segments() {
                machine
                    .address_space_mut()
                    .load_bytes(seg.load_address, &seg.bytes)?;
            }
            if is_esp_style && let Some(ep) = image.entry_point() {
                machine.set_entry_addr(ep);
            }
            load_elf_symbols(fw_path)
        };
        let mem_regions = machine
            .address_space()
            .segments()
            .iter()
            .map(|seg| MemRegionInfo {
                name: seg.name.clone(),
                start: seg.base() as u32,
                size: seg.len(),
            })
            .collect();

        let mut host = Self {
            soc_name: soc_name.to_string(),
            arch_tag,
            arch,
            is_riscv,
            core_count,
            has_network,
            env_settings: env_settings.clone(),
            wifi_medium,
            rf_medium,
            fw_path: fw_path.to_path_buf(),
            board,
            svd,
            symbols,
            mem_regions,
            breakpoints: Vec::new(),
            logic: LogicAnalyzer::new(),
            bus_packets,
            machine: Some(machine),
            handles: Arc::new(handles),
            worker: None,
            worker_rev: 0,
            uart_tx,
            uart_rx,
            spi_tx,
            i2c_writes,
            ssd1306,
            oled_latest_frame,
            tft,
            led_on,
            gpio_log,
            pin_levels,
            pin_edges,
            button_pressed: true,
            button_states: HashMap::new(),
            encoder_pos: HashMap::new(),
            adc_value: 2048,
            tmp102_temp_c: 25.0,
            prev_regs: Vec::new(),
            telemetry: Telemetry {
                tft_width: tft_dims.0,
                tft_height: tft_dims.1,
                tft_rgba: blank_tft_rgba(tft_dims.0, tft_dims.1),
                ..Telemetry::default()
            },
        };
        host.init_input_pins();
        if let Some(m) = host.machine.as_mut() {
            m.reset()?;
        }
        let init_status = if fw_missing { "NO FW" } else { "READY" };
        host.refresh_telemetry(init_status, None);
        host.sample_logic(None);
        Ok(host)
    }

    /// Releases all bound host TCP port-forwarding listeners (prevents `EADDRINUSE` on reload).
    pub fn release_port_forwards(&self) {
        if let Some(m) = self.wifi_medium.as_ref()
            && let Ok(mut w) = m.lock()
        {
            w.clear_port_forwards();
        }
    }

    /// Re-binds all configured host TCP port forwards (used if a reload fails and rolls back).
    pub fn restore_port_forwards(&self, env: &EnvironmentSettings) {
        let Ok(cfg) = env.to_wifi_config() else {
            return;
        };
        if let Some(m) = self.wifi_medium.as_ref()
            && let Ok(mut w) = m.lock()
        {
            w.clear_port_forwards();
            for fwd in cfg.port_forwards {
                if let Err(err) = w.add_port_forward(fwd) {
                    eprintln!("[rsemu-ui] warn: failed to restore port forward: {err}");
                }
            }
        }
    }

    /// Re-applies global virtual Wi-Fi environment settings onto this session,
    /// rebuilding the machine and medium cleanly when the active SoC supports networking.
    pub fn apply_env_wifi(&mut self, env: &EnvironmentSettings) -> Result<(), String> {
        let _ = env.to_wifi_config()?;
        self.stop_async();
        self.env_settings = env.clone();
        if self.has_network {
            self.release_port_forwards();
            let next = match Self::load_custom_with_env(
                &self.soc_name,
                &self.fw_path,
                self.board.clone(),
                env,
            ) {
                Ok(n) => n,
                Err(err) => {
                    self.restore_port_forwards(env);
                    return Err(err);
                }
            };
            *self = next;
        }
        Ok(())
    }

    /// Starts continuous non-blocking emulation on a dedicated background worker thread.
    pub fn start_async(&mut self, speed: SpeedMode, mmio_trace: bool) {
        if self.worker.is_some() {
            return;
        }
        let Some(machine) = self.machine.take() else {
            return;
        };
        let bps: Vec<u32> = self
            .breakpoints
            .iter()
            .filter(|b| b.enabled)
            .map(|b| b.addr)
            .collect();
        self.worker_rev = 0;
        self.telemetry.stop_label = "RUNNING".to_string();
        self.worker = Some(SimWorker::spawn(
            machine,
            Arc::clone(&self.handles),
            Arc::clone(&self.pin_levels),
            Arc::clone(&self.pin_edges),
            self.arch,
            bps,
            speed,
            mmio_trace,
        ));
    }

    /// Stops the background worker thread and reclaims `SimMachine` cleanly.
    pub fn stop_async(&mut self) {
        if let Some(worker) = self.worker.take()
            && let Some(machine) = worker.stop()
        {
            self.machine = Some(machine);
            let label = if self.telemetry.stop_label == "RUNNING" {
                "PAUSED".to_string()
            } else {
                self.telemetry.stop_label.clone()
            };
            self.refresh_telemetry(&label, self.telemetry.fault.clone());
        }
    }

    /// Updates pacing speed on the active background worker (0 ms, non-blocking).
    pub fn set_async_speed(&self, speed: SpeedMode) {
        if let Some(w) = &self.worker {
            w.send(WorkerCmd::SetSpeed(speed));
        }
    }

    /// Toggles MMIO heatmap tracing (enabled only when the SVD sidebar is visible).
    pub fn set_mmio_trace(&mut self, enabled: bool) {
        if let Some(w) = &self.worker {
            w.send(WorkerCmd::SetMmioTrace(enabled));
        } else if let Some(m) = self.machine.as_mut() {
            m.address_space_mut().enable_mmio_trace(enabled);
        }
    }

    /// Polls the latest snapshot from the background worker without blocking the UI thread.
    /// Returns `false` if the worker halted (breakpoint/fault/halt).
    pub fn poll_async(&mut self) -> bool {
        let Some(snap) = self.worker.as_ref().and_then(SimWorker::latest_snapshot) else {
            return false;
        };
        if snap.rev != self.worker_rev {
            self.worker_rev = snap.rev;
            self.telemetry.pc = snap.pc;
            self.telemetry.sp = snap.sp;
            self.telemetry.active_symbol = resolve_symbol(&self.symbols, snap.pc);
            self.telemetry.total_insns = snap.total_insns;
            self.telemetry.virtual_time_us = snap.virtual_time_us;
            self.telemetry.cpu_hz = snap.cpu_hz;
            self.telemetry.stop_label = snap.stop_label.clone();
            self.telemetry.core_regs = self.build_core_regs_from_values(&snap.reg_values);
            if let Some(msg) = snap.fault_msg {
                self.telemetry.fault = Some(FaultDiagnostic {
                    message: msg,
                    pc: snap.pc,
                    sp: snap.sp,
                    symbol: resolve_symbol(&self.symbols, snap.pc),
                    hint: "CPU halted on background worker".to_string(),
                });
            }
            self.refresh_device_telemetry();
            self.sample_logic(None);
        }
        if snap.halted {
            self.stop_async();
            return false;
        }
        true
    }

    /// Resets the machine, clears captured logs, and re-seeds `"OK"` into UART RX.
    pub fn reset(&mut self) -> Result<(), String> {
        self.stop_async();
        if let Ok(mut tx) = self.uart_tx.lock() {
            tx.clear();
        }
        if let Ok(mut rx) = self.uart_rx.lock() {
            rx.clear();
            rx.extend(b"OK");
        }
        if let Ok(mut spi) = self.spi_tx.lock() {
            spi.clear();
        }
        if let Ok(mut i2c) = self.i2c_writes.lock() {
            i2c.clear();
        }
        if let Ok(mut led) = self.led_on.lock() {
            *led = false;
        }
        if let Ok(mut log) = self.gpio_log.lock() {
            log.clear();
        }
        if let Ok(mut map) = self.pin_levels.lock() {
            map.clear();
        }
        if let Ok(mut q) = self.pin_edges.lock() {
            q.clear();
        }
        if let Ok(mut pkts) = self.bus_packets.lock() {
            pkts.clear();
        }
        if let Some(disp) = &self.ssd1306
            && let Ok(mut d) = disp.lock()
        {
            d.reset();
        }
        if let Ok(mut slot) = self.oled_latest_frame.lock() {
            *slot = None;
        }
        if let Some(tft) = &self.tft
            && let Some(mut d) = tft.lock()
        {
            d.reset();
        }
        self.logic.clear();
        self.prev_regs.clear();
        self.init_input_pins();
        if let Some(m) = self.machine.as_mut() {
            m.reset()?;
        }
        self.telemetry.oled_rgba = blank_oled_rgba();
        self.telemetry.oled_rev = self.telemetry.oled_rev.wrapping_add(1);
        self.telemetry.tft_rgba =
            blank_tft_rgba(self.telemetry.tft_width, self.telemetry.tft_height);
        self.telemetry.tft_rev = self.telemetry.tft_rev.wrapping_add(1);
        self.telemetry.tft_nonzero_pixels = 0;
        self.refresh_telemetry("READY", None);
        self.sample_logic(None);
        Ok(())
    }

    /// Initializes all GPIO input pins for buttons and rotary encoders to their idle states.
    fn init_input_pins(&mut self) {
        let bindings = self.board.peripherals.clone();
        for b in &bindings {
            match b.kind {
                PeripheralKind::Button => {
                    let pressed = if b.active_high {
                        self.button_pressed
                    } else {
                        false
                    };
                    self.button_states.insert(b.id, pressed);
                    let high = if b.active_high { pressed } else { !pressed };
                    if let Some(pin_name) = b.pin.as_deref() {
                        self.drive_gpio_pin(pin_name, high);
                    }
                }
                PeripheralKind::RotaryEncoder => {
                    self.encoder_pos.entry(b.id).or_insert(0);
                    let idle = b.pull_up;
                    for pin_opt in [&b.pin, &b.secondary_pin, &b.tertiary_pin] {
                        if let Some(pin_name) = pin_opt.as_deref() {
                            self.drive_gpio_pin(pin_name, idle);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn drive_gpio_pin(&self, pin_name: &str, high: bool) {
        let port = PeripheralBinding::gpio_port(pin_name);
        let Some(pin) = PeripheralBinding::pin_index(pin_name) else {
            return;
        };
        if let Some(h) = self.handles.stm32_gpio_inputs.get(port) {
            h.set_pin(pin, high);
        }
        if let Some(h) = self.handles.esp32_gpio_inputs.get(port) {
            h.set_pin(pin, high);
        }
        if let Ok(mut map) = self.pin_levels.lock() {
            map.insert(pin_name.to_string(), high);
        }
        if let Ok(mut q) = self.pin_edges.lock() {
            q.push_back((pin_name.to_string(), high));
            if q.len() > 256 {
                q.pop_front();
            }
        }
    }

    /// Drives the first bound button input pin (`PA2` on STM32, `GPIO3` on ESP32 by default).
    pub fn set_button(&mut self, pressed: bool) {
        self.button_pressed = pressed;
        if let Some(id) = self
            .board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::Button)
            .map(|p| p.id)
        {
            self.set_button_by_id(id, pressed);
        } else {
            let (port, pin) = self.button_pin();
            if let Some(h) = self.handles.stm32_gpio_inputs.get(port) {
                h.set_pin(pin, pressed);
            }
            if let Some(h) = self.handles.esp32_gpio_inputs.get(port) {
                h.set_pin(pin, pressed);
            }
        }
    }

    /// Drives a specific button peripheral by `id`, honoring its `active_high` polarity.
    pub fn set_button_by_id(&mut self, id: u32, pressed: bool) {
        self.button_states.insert(id, pressed);
        if let Some(b) = self.board.peripherals.iter().find(|p| p.id == id).cloned() {
            if b.active_high {
                self.button_pressed = pressed;
            }
            let high = if b.active_high { pressed } else { !pressed };
            if let Some(pin_name) = b.pin.as_deref() {
                self.drive_gpio_pin(pin_name, high);
                self.sample_logic(Some((pin_name, if pressed { "BTN↓" } else { "BTN↑" })));
            }
        }
    }

    /// Injects one KY-040 quadrature detent (`delta > 0` CW, `delta < 0` CCW).
    /// When the background worker is running, schedules non-blocking virtual-time pulses (0 ms UI latency);
    /// when paused, advances synchronously across the falling CLK edge.
    pub fn rotate_encoder(&mut self, id: u32, delta: i32) {
        let Some(b) = self.board.peripherals.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let (Some(clk), Some(dt)) = (b.pin.as_deref(), b.secondary_pin.as_deref()) else {
            return;
        };
        *self.encoder_pos.entry(id).or_insert(0) += delta;
        let dt_level = delta > 0;
        if let Some(worker) = &self.worker {
            if let (Some(clk_idx), Some(dt_idx)) = (
                PeripheralBinding::pin_index(clk),
                PeripheralBinding::pin_index(dt),
            ) {
                let clk_port = PeripheralBinding::gpio_port(clk).to_string();
                let dt_port = PeripheralBinding::gpio_port(dt).to_string();
                worker.send(WorkerCmd::EnqueuePulses(vec![
                    TimedGpioPulse {
                        delay_ms: 0,
                        port: clk_port.clone(),
                        pin: clk_idx,
                        high: true,
                    },
                    TimedGpioPulse {
                        delay_ms: 0,
                        port: dt_port.clone(),
                        pin: dt_idx,
                        high: dt_level,
                    },
                    TimedGpioPulse {
                        delay_ms: 12,
                        port: clk_port.clone(),
                        pin: clk_idx,
                        high: false,
                    },
                    TimedGpioPulse {
                        delay_ms: 15,
                        port: clk_port,
                        pin: clk_idx,
                        high: true,
                    },
                    TimedGpioPulse {
                        delay_ms: 0,
                        port: dt_port,
                        pin: dt_idx,
                        high: true,
                    },
                ]));
            }
            return;
        }
        self.drive_gpio_pin(clk, true);
        self.drive_gpio_pin(dt, dt_level);
        self.step_virtual_ms(12);
        self.drive_gpio_pin(clk, false);
        self.step_virtual_ms(15);
        self.drive_gpio_pin(clk, true);
        self.drive_gpio_pin(dt, true);
        self.step_virtual_ms(12);
        self.sample_logic(Some((clk, if delta > 0 { "ENC+" } else { "ENC-" })));
    }

    /// Injects a short press pulse on a KY-040 encoder's push switch (`SW`, active-low).
    /// Non-blocking when the background worker is running.
    pub fn press_encoder_sw(&mut self, id: u32) {
        let Some(b) = self.board.peripherals.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let Some(sw) = b.tertiary_pin.as_deref() else {
            return;
        };
        if let Some(worker) = &self.worker {
            if let Some(sw_idx) = PeripheralBinding::pin_index(sw) {
                let sw_port = PeripheralBinding::gpio_port(sw).to_string();
                worker.send(WorkerCmd::EnqueuePulses(vec![
                    TimedGpioPulse {
                        delay_ms: 0,
                        port: sw_port.clone(),
                        pin: sw_idx,
                        high: true,
                    },
                    TimedGpioPulse {
                        delay_ms: 12,
                        port: sw_port.clone(),
                        pin: sw_idx,
                        high: false,
                    },
                    TimedGpioPulse {
                        delay_ms: 18,
                        port: sw_port,
                        pin: sw_idx,
                        high: true,
                    },
                ]));
            }
            return;
        }
        self.drive_gpio_pin(sw, true);
        self.step_virtual_ms(12);
        self.drive_gpio_pin(sw, false);
        self.step_virtual_ms(18);
        self.drive_gpio_pin(sw, true);
        self.step_virtual_ms(12);
        self.sample_logic(Some((sw, "SW↓")));
    }

    /// Advances the emulator until at least `ms` of virtual time have elapsed (bounded for safety).
    pub fn step_virtual_ms(&mut self, ms: u64) {
        let Some(start_ps) = self.machine.as_ref().map(SimMachine::now_ps) else {
            return;
        };
        let target_ps = start_ps.saturating_add(ms.saturating_mul(1_000_000_000));
        for _ in 0..200 {
            if self
                .machine
                .as_ref()
                .is_none_or(|m| m.now_ps() >= target_ps)
            {
                break;
            }
            if !self.step_batch(500_000) {
                break;
            }
        }
    }

    /// Updates the virtual potentiometer ADC value (`0..=4095`).
    pub fn set_adc(&mut self, value: u16) {
        self.adc_value = value.min(4095);
        for handle in self.handles.stm32_adc_inputs.values() {
            handle.set_channel(0, self.adc_value);
        }
        self.sample_logic(None);
    }

    /// Updates the virtual TMP102 ambient temperature in °C (`-40.0..=125.0`).
    pub fn set_temp_c(&mut self, temp_c: f32) {
        self.tmp102_temp_c = temp_c.clamp(-40.0, 125.0);
    }

    /// Enqueues incoming UART RX bytes for the firmware to read.
    pub fn send_uart_rx(&mut self, bytes: &[u8]) {
        if let Ok(mut rx) = self.uart_rx.lock() {
            rx.extend(bytes);
        }
        let ascii = String::from_utf8_lossy(bytes).trim().to_string();
        if !ascii.is_empty() {
            push_packet(
                &self.bus_packets,
                self.telemetry.virtual_time_us,
                "UART",
                "RX",
                &ascii,
            );
            self.sample_logic(Some((if self.is_riscv { "GPIO21" } else { "PA9" }, "RX")));
        }
    }

    /// Clears captured UART TX console text.
    pub fn clear_uart(&mut self) {
        if let Ok(mut tx) = self.uart_tx.lock() {
            tx.clear();
        }
        self.telemetry.uart_text.clear();
    }

    /// Clears captured bus packets.
    pub fn clear_bus_packets(&mut self) {
        if let Ok(mut pkts) = self.bus_packets.lock() {
            pkts.clear();
        }
    }

    /// Adds or toggles a breakpoint at `addr`.
    pub fn toggle_breakpoint(&mut self, addr: u32, label: Option<String>) {
        let aligned = addr & !1;
        if let Some(idx) = self.breakpoints.iter().position(|bp| bp.addr == aligned) {
            self.breakpoints.remove(idx);
        } else {
            self.breakpoints.push(Breakpoint {
                addr: aligned,
                label,
                enabled: true,
            });
        }
    }

    /// Adds a breakpoint at `addr` if absent; returns `true` when newly inserted.
    pub fn add_breakpoint(&mut self, addr: u32, label: Option<String>) -> bool {
        let aligned = addr & !1;
        if self.breakpoints.iter().any(|bp| bp.addr == aligned) {
            return false;
        }
        self.breakpoints.push(Breakpoint {
            addr: aligned,
            label,
            enabled: true,
        });
        true
    }

    /// Removes the breakpoint at `addr` if present; returns `true` when removed.
    pub fn remove_breakpoint(&mut self, addr: u32) -> bool {
        let aligned = addr & !1;
        if let Some(idx) = self.breakpoints.iter().position(|bp| bp.addr == aligned) {
            self.breakpoints.remove(idx);
            true
        } else {
            false
        }
    }

    /// Reads raw bytes from target memory (clamped to 4096 bytes) for GDB RSP / inspection.
    pub fn read_mem_bytes(&self, addr: u32, len: usize) -> Option<Vec<u8>> {
        let machine = self.machine.as_ref()?;
        let clamped = len.clamp(1, 4096);
        let mut buf = vec![0u8; clamped];
        machine.read_mem(u64::from(addr), &mut buf).ok()?;
        Some(buf)
    }

    /// Advances the emulator by up to `max_insns`, honoring breakpoints and recording telemetry.
    pub fn step_batch(&mut self, max_insns: u64) -> bool {
        self.stop_async();
        let Some(machine) = self.machine.as_mut() else {
            return false;
        };
        let chunk = if self.breakpoints.iter().any(|b| b.enabled) {
            max_insns.min(1_000)
        } else {
            max_insns
        };
        let mut executed = 0u64;
        let mut last_label = "RUNNING";
        let mut keep_running = true;
        let mut fault = None;

        while executed < max_insns {
            let step = chunk.min(max_insns - executed);
            match machine.run_insns_with_reason(step) {
                Ok((insns, reason)) => {
                    executed = executed.saturating_add(insns.max(1));
                    let pc = (machine.pc() as u32) & !1;
                    if self.breakpoints.iter().any(|b| b.enabled && b.addr == pc) {
                        last_label = "BREAKPOINT";
                        keep_running = false;
                        break;
                    }
                    match reason {
                        StopReason::Wfi => {
                            last_label = "WFI";
                            keep_running = false;
                            break;
                        }
                        StopReason::Halted => {
                            last_label = "HALTED";
                            keep_running = false;
                            break;
                        }
                        StopReason::Fault(err) => {
                            let sym = resolve_symbol(&self.symbols, pc);
                            fault = Some(FaultDiagnostic {
                                message: err,
                                pc,
                                sp: machine.sp() as u32,
                                symbol: sym,
                                hint: "Check unmapped MMIO access, stack overflow, or invalid jump target.".to_string(),
                            });
                            last_label = "FAULT";
                            keep_running = false;
                            break;
                        }
                        StopReason::BudgetReached | StopReason::MmioStop => {
                            last_label = "RUNNING";
                        }
                    }
                }
                Err(err) => {
                    let pc = machine.pc() as u32;
                    fault = Some(FaultDiagnostic {
                        message: err,
                        pc,
                        sp: machine.sp() as u32,
                        symbol: resolve_symbol(&self.symbols, pc),
                        hint: "CPU backend returned an error during execution.".to_string(),
                    });
                    last_label = "ERR";
                    keep_running = false;
                    break;
                }
            }
        }

        let prev_i2c = self.telemetry.oled_bytes_written;
        self.refresh_telemetry(last_label, fault);
        let event = if self.telemetry.oled_bytes_written > prev_i2c {
            Some((if self.is_riscv { "GPIO5" } else { "PB6" }, "I2C"))
        } else {
            None
        };
        self.sample_logic(event);
        keep_running
    }

    /// Runs a bounded batch for scenes so HAL presets display completed PASS output.
    pub fn run_demo_to_pass(&mut self) {
        for _ in 0..40 {
            let keep = self.step_batch(100_000);
            if !keep || self.telemetry.uart_text.contains(":PASS") {
                break;
            }
        }
        if self.telemetry.uart_text.contains(":PASS") {
            self.telemetry.stop_label = "PASS".to_string();
        }
    }

    /// Reads a live 32-bit MMIO register value (used by the SVD Register Browser).
    pub fn read_mmio_u32(&mut self, addr: u64) -> Option<u32> {
        self.machine
            .as_mut()?
            .read_mmio(addr, AccessWidth::Word)
            .ok()
    }

    /// Returns recorded MMIO access info for a single SVD register address.
    pub fn mmio_access(&self, addr: u64) -> Option<MmioAccessEntry> {
        self.machine.as_ref()?.address_space().mmio_access(addr)
    }

    /// Returns live MMIO heat status for a single SVD register address.
    pub fn mmio_reg_heat(&self, addr: u64) -> (MmioHeat, u64) {
        match self.mmio_access(addr) {
            Some(entry) => {
                let latest = entry.last_read_seq.max(entry.last_write_seq);
                (
                    MmioHeat::from_flags(entry.read_count > 0, entry.write_count > 0),
                    latest,
                )
            }
            None => (MmioHeat::Idle, 0),
        }
    }

    /// Returns live MMIO heat status across an entire peripheral's `[base, base + 0x400)` range.
    pub fn mmio_periph_heat(&self, base: u64, span: u64) -> (MmioHeat, u64) {
        let Some(machine) = self.machine.as_ref() else {
            return (MmioHeat::Idle, 0);
        };
        match machine
            .address_space()
            .mmio_range_summary(base, base.saturating_add(span.max(0x400)))
        {
            Some((latest, read, write)) => (MmioHeat::from_flags(read, write), latest),
            None => (MmioHeat::Idle, 0),
        }
    }

    /// Flips a single bit in a live 32-bit MMIO register via `write_mmio`.
    pub fn toggle_mmio_bit(&mut self, addr: u64, bit: u8) {
        if bit >= 32 {
            return;
        }
        let cur = self.read_mmio_u32(addr).unwrap_or(0);
        let next = cur ^ (1u32 << bit);
        if let Some(m) = self.machine.as_mut() {
            let _ = m.write_mmio(addr, AccessWidth::Word, next);
        }
        self.refresh_telemetry(&self.telemetry.stop_label.clone(), None);
        self.sample_logic(None);
    }

    /// Reads bytes from RAM/Flash (or falls back to word MMIO reads) and formats a Hexdump.
    pub fn read_hexdump(&mut self, start_addr: u32, len: usize) -> String {
        let Some(machine) = self.machine.as_mut() else {
            return String::new();
        };
        let len = len.clamp(16, 256);
        let mut buf = vec![0u8; len];
        let mem_ok = machine.read_mem(u64::from(start_addr), &mut buf).is_ok();
        if !mem_ok {
            for off in (0..len).step_by(4) {
                let word = machine
                    .read_mmio(
                        u64::from(start_addr.wrapping_add(off as u32)),
                        AccessWidth::Word,
                    )
                    .unwrap_or(0);
                let bytes = word.to_le_bytes();
                for j in 0..4 {
                    if off + j < len {
                        buf[off + j] = bytes[j];
                    }
                }
            }
        }
        let mut lines = Vec::new();
        for row_off in (0..len).step_by(16) {
            let addr = start_addr.wrapping_add(row_off as u32);
            let slice = &buf[row_off..(row_off + 16).min(len)];
            let hex_part = slice
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            let ascii_part: String = slice
                .iter()
                .map(|&b| {
                    if (0x20..=0x7E).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            lines.push(format!("{addr:08X}: {hex_part:<47}  |{ascii_part}|"));
        }
        lines.join("\n")
    }

    /// Disassembles instructions starting around the current `PC`.
    pub fn disassembly(&self, max_lines: usize) -> Vec<DisasmLine> {
        let Some(machine) = self.machine.as_ref() else {
            return Vec::new();
        };
        let pc = match self.arch {
            ArchKind::Xtensa => machine.pc() as u32,
            _ => (machine.pc() as u32) & !1,
        };
        let base = pc.saturating_sub(8);
        let mut buf = vec![0u8; 64];
        if machine.read_mem(u64::from(base), &mut buf).is_err() {
            return Vec::new();
        }
        if self.arch == ArchKind::Xtensa {
            let mut out = Vec::new();
            let mut off = 0usize;
            while off + 4 <= buf.len() && out.len() < max_lines {
                let addr = base.wrapping_add(off as u32);
                let chunk = &buf[off..off + 4];
                let bytes_hex = chunk
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let sym = self
                    .symbols
                    .iter()
                    .find(|s| s.addr == addr)
                    .map(|s| s.name.clone());
                out.push(DisasmLine {
                    addr,
                    bytes_hex: bytes_hex.clone(),
                    mnemonic: format!(".byte   {bytes_hex}"),
                    symbol: sym,
                });
                off += 4;
            }
            return out;
        }
        disassemble_window(base, &buf, self.is_riscv, &self.symbols, max_lines)
    }

    pub fn bus_packet_snapshot(&self, limit: usize) -> Vec<BusPacket> {
        self.bus_packets
            .lock()
            .map(|q| q.iter().rev().take(limit).cloned().collect())
            .unwrap_or_default()
    }

    fn button_pin(&self) -> (&'static str, u8) {
        self.board
            .peripherals
            .iter()
            .find(|p| p.kind == PeripheralKind::Button)
            .and_then(|p| p.pin.as_deref())
            .map(|pin| {
                (
                    PeripheralBinding::gpio_port(pin),
                    PeripheralBinding::pin_index(pin).unwrap_or(if self.is_riscv { 3 } else { 2 }),
                )
            })
            .unwrap_or_else(|| {
                (
                    if self.is_riscv { "GPIO" } else { "GPIOA" },
                    if self.is_riscv { 3 } else { 2 },
                )
            })
    }

    fn sample_logic(&mut self, event: Option<(&str, &str)>) {
        // First collect any recent real GPIO edges from firmware outputs or external inputs.
        let mut drained: Vec<(String, bool)> = Vec::new();
        if let Ok(mut q) = self.pin_edges.lock() {
            // Keep at most the latest 12 edge transitions per tick so rapid SPI CS/DC bursts
            // show crisp square waves without overflowing the ring buffer.
            let skip = q.len().saturating_sub(12);
            for _ in 0..skip {
                let _ = q.pop_front();
            }
            while let Some(edge) = q.pop_front() {
                drained.push(edge);
            }
        }

        let mut levels = self
            .pin_levels
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        let adc_pins: Vec<String> = self
            .board
            .peripherals
            .iter()
            .filter(|p| p.kind == PeripheralKind::AdcPot)
            .filter_map(|p| p.pin.clone())
            .collect();
        let adc_val = f32::from(self.adc_value) / 4095.0;

        // Collect all pins to sample (active probes + all board-bound pins).
        let mut pins: Vec<String> = self.board.probes.clone();
        for p in &self.board.peripherals {
            for (pin_name, _) in p.claimed_pins() {
                if !pins.contains(&pin_name) {
                    pins.push(pin_name);
                }
            }
        }

        // Replay drained real edges so transitions are visibly captured on the waveform.
        let now_us = self.telemetry.virtual_time_us;
        let edge_count = drained.len() as u64;
        for (idx, (edge_pin, high)) in drained.into_iter().enumerate() {
            levels.insert(edge_pin.clone(), high);
            let sample_pairs: Vec<(&str, f32)> = pins
                .iter()
                .map(|pin| {
                    let v = if adc_pins.contains(pin) {
                        adc_val
                    } else if levels.get(pin).copied().unwrap_or(false) {
                        1.0
                    } else {
                        0.0
                    };
                    (pin.as_str(), v)
                })
                .collect();
            let marker = if high { "↑" } else { "↓" };
            // Spread rapid intra-tick edges slightly backwards from `now_us` so they stay
            // distinct even when zoomed into 1 µs..100 µs timebases.
            let edge_ts = now_us.saturating_sub(edge_count.saturating_sub(idx as u64));
            self.logic
                .record(edge_ts, &sample_pairs, Some((&edge_pin, marker)));
        }

        // Always record the current steady-state snapshot for every probed/bound pin.
        let sample_pairs: Vec<(&str, f32)> = pins
            .iter()
            .map(|pin| {
                let v = if adc_pins.contains(pin) {
                    adc_val
                } else if levels.get(pin).copied().unwrap_or(false) {
                    1.0
                } else {
                    0.0
                };
                (pin.as_str(), v)
            })
            .collect();
        self.logic.record(now_us, &sample_pairs, event);
    }

    fn refresh_telemetry(&mut self, stop_label: &str, fault: Option<FaultDiagnostic>) {
        if let Some(machine) = self.machine.as_ref() {
            let pc = machine.pc() as u32;
            let sp = machine.sp() as u32;
            let total_insns = machine.total_insns();
            let virtual_time_us = machine.now_ps() / 1_000_000;
            let cpu_hz = machine.clocks().hz("cpu");
            let core_regs = self.read_core_regs(pc, sp);

            self.telemetry.pc = pc;
            self.telemetry.sp = sp;
            self.telemetry.active_symbol = resolve_symbol(&self.symbols, pc);
            self.telemetry.core_regs = core_regs;
            self.telemetry.total_insns = total_insns;
            self.telemetry.virtual_time_us = virtual_time_us;
            self.telemetry.cpu_hz = cpu_hz;
        }
        self.telemetry.stop_label = stop_label.to_string();
        self.telemetry.fault = fault;
        self.refresh_device_telemetry();
    }

    fn refresh_device_telemetry(&mut self) {
        self.telemetry.led_on = self.led_on.lock().map(|v| *v).unwrap_or(false);
        self.telemetry.uart_text = self
            .uart_tx
            .lock()
            .map(|v| String::from_utf8_lossy(&v).into_owned())
            .unwrap_or_default();
        self.telemetry.spi_hex = self.spi_tx.lock().map(|v| to_hex(&v)).unwrap_or_default();
        self.telemetry.i2c_hex = self
            .i2c_writes
            .lock()
            .map(|v| to_hex(&v))
            .unwrap_or_default();
        self.telemetry.gpio_log = self
            .gpio_log
            .lock()
            .map(|v| v.join("  "))
            .unwrap_or_default();

        if let Some(disp) = &self.ssd1306
            && let Ok(mut d) = disp.lock()
        {
            self.telemetry.oled_bytes_written = d.data_bytes_written() as usize;
            self.telemetry.oled_nonzero_bytes = d.nonzero_bytes();
            let pending = self
                .oled_latest_frame
                .lock()
                .ok()
                .and_then(|mut s| s.take())
                .or_else(|| d.latest_frame());
            if let Some(frame) = pending {
                self.telemetry.ssd1306_ready = true;
                let mut next = vec![0u8; (OLED_WIDTH * OLED_HEIGHT * 4) as usize];
                for (idx, &argb) in frame
                    .iter()
                    .take((OLED_WIDTH * OLED_HEIGHT) as usize)
                    .enumerate()
                {
                    let on = (argb & 0x00FF_FFFF) != 0;
                    let off = idx * 4;
                    if on {
                        next[off] = 0x5E;
                        next[off + 1] = 0xE7;
                        next[off + 2] = 0xFF;
                        next[off + 3] = 0xFF;
                    } else {
                        next[off] = 0x0A;
                        next[off + 1] = 0x10;
                        next[off + 2] = 0x1A;
                        next[off + 3] = 0xFF;
                    }
                }
                if next != self.telemetry.oled_rgba {
                    self.telemetry.oled_rgba = next;
                    self.telemetry.oled_rev = self.telemetry.oled_rev.wrapping_add(1);
                }
            }
        }

        if let Some(tft) = &self.tft
            && let Some(mut d) = tft.lock()
        {
            self.telemetry.tft_nonzero_pixels = d.nonzero_pixels();
            if d.latest_frame().is_some() {
                self.telemetry.tft_ready = true;
                let next = d.render_rgba();
                if next != self.telemetry.tft_rgba {
                    self.telemetry.tft_rgba = next;
                    self.telemetry.tft_rev = self.telemetry.tft_rev.wrapping_add(1);
                }
            }
        }
    }

    fn read_core_regs(&mut self, pc: u32, sp: u32) -> Vec<RegEntry> {
        let specs: &[(&'static str, u32)] = match self.arch {
            ArchKind::Riscv32 => &[
                ("pc", u32::MAX),
                ("ra", 1),
                ("sp", 2),
                ("gp", 3),
                ("tp", 4),
                ("t0", 5),
                ("t1", 6),
                ("t2", 7),
                ("s0", 8),
                ("s1", 9),
                ("a0", 10),
                ("a1", 11),
                ("a2", 12),
                ("a3", 13),
                ("a4", 14),
                ("a5", 15),
                ("a6", 16),
                ("a7", 17),
            ],
            ArchKind::Xtensa => &[
                ("pc", u32::MAX),
                ("sp", 1),
                ("a0", 0),
                ("a1", 1),
                ("a2", 2),
                ("a3", 3),
                ("a4", 4),
                ("a5", 5),
                ("a6", 6),
                ("a7", 7),
                ("a8", 8),
                ("a9", 9),
                ("a10", 10),
                ("a11", 11),
                ("a12", 12),
                ("a13", 13),
                ("a14", 14),
                ("a15", 15),
            ],
            ArchKind::ArmM => &[
                ("PC", u32::MAX),
                ("SP", 13),
                ("LR", 14),
                ("R0", 0),
                ("R1", 1),
                ("R2", 2),
                ("R3", 3),
                ("R4", 4),
                ("R5", 5),
                ("R6", 6),
                ("R7", 7),
                ("R8", 8),
                ("R9", 9),
                ("R10", 10),
                ("R11", 11),
                ("R12", 12),
            ],
        };

        let mut next_vals = Vec::with_capacity(specs.len());
        let machine = self.machine.as_ref();
        for (i, &(_, idx)) in specs.iter().enumerate() {
            let val = if idx == u32::MAX {
                pc
            } else if (i == 1 && matches!(self.arch, ArchKind::ArmM | ArchKind::Xtensa))
                || (self.arch == ArchKind::Riscv32 && idx == 2)
            {
                sp
            } else {
                machine.and_then(|m| m.read_reg(idx).ok()).unwrap_or(0) as u32
            };
            next_vals.push(val);
        }
        self.build_core_regs_from_values(&next_vals)
    }

    fn build_core_regs_from_values(&mut self, vals: &[u32]) -> Vec<RegEntry> {
        let names: &[&'static str] = match self.arch {
            ArchKind::Riscv32 => &[
                "pc", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3",
                "a4", "a5", "a6", "a7",
            ],
            ArchKind::Xtensa => &[
                "pc", "sp", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9", "a10",
                "a11", "a12", "a13", "a14", "a15",
            ],
            ArchKind::ArmM => &[
                "PC", "SP", "LR", "R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "R8", "R9",
                "R10", "R11", "R12",
            ],
        };
        let mut entries = Vec::with_capacity(names.len());
        for (i, &name) in names.iter().enumerate() {
            let val = vals.get(i).copied().unwrap_or(0);
            let changed = self.prev_regs.get(i).is_some_and(|&old| old != val);
            entries.push(RegEntry {
                name,
                value: val,
                changed,
            });
        }
        self.prev_regs = vals.to_vec();
        entries
    }
}

fn push_packet(
    q: &Arc<Mutex<VecDeque<BusPacket>>>,
    time_us: u64,
    bus: &str,
    dir: &str,
    data: &str,
) {
    if let Ok(mut list) = q.lock() {
        list.push_back(BusPacket {
            time_us,
            bus: bus.to_string(),
            dir: dir.to_string(),
            data: data.to_string(),
        });
        if list.len() > 80 {
            list.pop_front();
        }
    }
}

fn blank_oled_rgba() -> Vec<u8> {
    let mut buf = vec![0u8; (OLED_WIDTH * OLED_HEIGHT * 4) as usize];
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = 0x0A;
        px[1] = 0x10;
        px[2] = 0x1A;
        px[3] = 0xFF;
    }
    buf
}

fn parse_pin_mapping(pin_name: &str) -> Option<PinMapping> {
    let pin = PeripheralBinding::pin_index(pin_name)?;
    let port = if let Some(rest) = pin_name.strip_prefix('P') {
        rest.chars().next().unwrap_or('A').to_string()
    } else {
        "0".to_string()
    };
    Some(PinMapping::new(port, pin))
}

fn blank_tft_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = 0x0A;
        px[1] = 0x10;
        px[2] = 0x1A;
        px[3] = 0xFF;
    }
    buf
}

fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if manifest.join("configs/soc").exists() {
        manifest
    } else {
        manifest.join("../..")
    }
}
