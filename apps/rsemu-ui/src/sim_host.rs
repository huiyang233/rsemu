//! Emulator session host wrapping `rsemu-soc` (`CpuEngine::Interp`) for `rsemu-ui`.
//!
//! Keeps simulation state, board peripheral adapters, and the 128x64 OLED RGBA buffer
//! strictly decoupled from Rune view rendering so the UI stays fast and idle-free.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rsemu_core::{
    FirmwareLoader, FrameUpdate, GpioListener, I2cSlave, SimMachine, SpiSlave, StopReason,
    UartDevice,
};
use rsemu_peripherals::ssd1306::Ssd1306I2c;
use rsemu_soc::schema::parse_u64_addr;
use rsemu_soc::{BoardDevices, BoardHandles, CpuEngine, SocArchConfig, SocBuilder};

pub const OLED_WIDTH: u32 = 128;
pub const OLED_HEIGHT: u32 = 64;

/// Built-in target presets wired to the official Rust HAL firmware suites in `firmware-tests/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardPreset {
    Stm32f4,
    Stm32f1,
    Stm32g4,
    Esp32c3,
    Esp32c6,
}

impl BoardPreset {
    pub const ALL: [Self; 5] = [
        Self::Stm32f4,
        Self::Stm32f1,
        Self::Stm32g4,
        Self::Esp32c3,
        Self::Esp32c6,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Stm32f4 => "STM32F407",
            Self::Stm32f1 => "STM32F103",
            Self::Stm32g4 => "STM32G431",
            Self::Esp32c3 => "ESP32-C3",
            Self::Esp32c6 => "ESP32-C6",
        }
    }

    pub const fn arch_tag(self) -> &'static str {
        match self {
            Self::Stm32f4 | Self::Stm32g4 => "Cortex-M4",
            Self::Stm32f1 => "Cortex-M3",
            Self::Esp32c3 => "RV32IMC",
            Self::Esp32c6 => "RV32IMAC",
        }
    }

    pub const fn soc_name(self) -> &'static str {
        match self {
            Self::Stm32f4 => "stm32f407",
            Self::Stm32f1 => "stm32f103",
            Self::Stm32g4 => "stm32g431cb",
            Self::Esp32c3 => "esp32c3",
            Self::Esp32c6 => "esp32c6",
        }
    }

    pub const fn fw_rel_path(self) -> &'static str {
        match self {
            Self::Stm32f4 => {
                "firmware-tests/hal-stm32f4/target/thumbv7em-none-eabihf/release/hal-stm32f4"
            }
            Self::Stm32f1 => {
                "firmware-tests/hal-stm32f1/target/thumbv7m-none-eabi/release/hal-stm32f1"
            }
            Self::Stm32g4 => {
                "firmware-tests/hal-stm32g4/target/thumbv7em-none-eabihf/release/hal-stm32g4"
            }
            Self::Esp32c3 => {
                "firmware-tests/hal-esp32c3/target/riscv32imc-unknown-none-elf/release/hal-esp32c3"
            }
            Self::Esp32c6 => {
                "firmware-tests/hal-esp32c6/target/riscv32imac-unknown-none-elf/release/hal-esp32c6"
            }
        }
    }

    pub const fn uart_name(self) -> &'static str {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => "USART1",
            Self::Esp32c3 | Self::Esp32c6 => "UART0",
        }
    }

    pub const fn spi_name(self) -> &'static str {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => "SPI1",
            Self::Esp32c3 | Self::Esp32c6 => "SPI2",
        }
    }

    pub const fn i2c_name(self) -> Option<&'static str> {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => Some("I2C1"),
            Self::Esp32c3 => Some("I2C0"),
            Self::Esp32c6 => None,
        }
    }

    pub const fn gpio_name(self) -> &'static str {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => "GPIOA",
            Self::Esp32c3 | Self::Esp32c6 => "GPIO",
        }
    }

    pub const fn led_pin(self) -> u8 {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => 1,
            Self::Esp32c3 | Self::Esp32c6 => 8,
        }
    }

    pub const fn button_pin(self) -> u8 {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => 2,
            Self::Esp32c3 | Self::Esp32c6 => 3,
        }
    }

    pub const fn is_riscv(self) -> bool {
        matches!(self, Self::Esp32c3 | Self::Esp32c6)
    }

    pub const fn pin_labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Stm32f4 | Self::Stm32f1 | Self::Stm32g4 => ("PA1", "PA2"),
            Self::Esp32c3 | Self::Esp32c6 => ("GPIO8", "GPIO3"),
        }
    }
}

struct CaptureUart {
    tx: Arc<Mutex<Vec<u8>>>,
    rx: Arc<Mutex<VecDeque<u8>>>,
}

impl UartDevice for CaptureUart {
    fn on_tx(&mut self, byte: u8) {
        if let Ok(mut tx) = self.tx.lock() {
            tx.push(byte);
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
}

impl SpiSlave for LoopbackSpi {
    fn transfer(&mut self, mosi: u8) -> u8 {
        if let Ok(mut tx) = self.tx.lock() {
            tx.push(mosi);
        }
        mosi ^ self.xor_mask
    }

    fn chip_select(&mut self, _active: bool) {}
    fn reset(&mut self) {}
}

struct SharedSsd1306 {
    inner: Arc<Mutex<Ssd1306I2c>>,
    writes: Arc<Mutex<Vec<u8>>>,
    latest_frame: Arc<Mutex<Option<Vec<u32>>>>,
}

impl I2cSlave for SharedSsd1306 {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        self.inner.lock().is_ok_and(|mut d| d.address(addr7, read))
    }

    fn write_byte(&mut self, data: u8) {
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
        if let Ok(mut d) = self.inner.lock() {
            d.stop();
            // Always keep the newest frame: `Ssd1306I2c::stop()` only snapshots when empty,
            // so a command-only init transaction would otherwise mask subsequent pixel writes.
            if let Some(frame) = d.latest_frame()
                && let Ok(mut slot) = self.latest_frame.lock()
            {
                *slot = Some(frame);
            }
        }
    }

    fn reset(&mut self) {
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
}

impl GpioListener for CaptureGpio {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if pin == self.led_pin
            && let Ok(mut led) = self.led_on.lock()
        {
            *led = high;
        }
        if let Ok(mut log) = self.log.lock() {
            let entry = if port.is_ascii_digit() {
                format!("GPIO{pin}={}", if high { 1 } else { 0 })
            } else {
                format!("P{port}{pin}={}", if high { 1 } else { 0 })
            };
            log.push(entry);
            if log.len() > 24 {
                log.remove(0);
            }
        }
    }
}

/// Snapshot of emulator registers, bus traffic, and display pixels consumed by the Rune view.
#[derive(Debug, Clone)]
pub struct Telemetry {
    pub pc: u32,
    pub sp: u32,
    pub regs: [u32; 4],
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
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            pc: 0,
            sp: 0,
            regs: [0; 4],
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
        }
    }
}

/// Live simulation host owning `SimMachine`, board handles, and captured device buffers.
pub struct SimHost {
    pub preset: BoardPreset,
    machine: SimMachine,
    handles: BoardHandles,
    uart_tx: Arc<Mutex<Vec<u8>>>,
    uart_rx: Arc<Mutex<VecDeque<u8>>>,
    spi_tx: Arc<Mutex<Vec<u8>>>,
    i2c_writes: Arc<Mutex<Vec<u8>>>,
    ssd1306: Option<Arc<Mutex<Ssd1306I2c>>>,
    oled_latest_frame: Arc<Mutex<Option<Vec<u32>>>>,
    led_on: Arc<Mutex<bool>>,
    gpio_log: Arc<Mutex<Vec<String>>>,
    pub button_pressed: bool,
    pub telemetry: Telemetry,
}

impl SimHost {
    /// Assembles a `SimHost` for `preset` using `CpuEngine::Interp` and loads its HAL ELF.
    pub fn load_preset(preset: BoardPreset) -> Result<Self, String> {
        let soc_path = resolve_soc_path(preset.soc_name())?;
        let config = SocBuilder::load_config(&soc_path)?;
        let svd_xml = config.svd_file.as_ref().and_then(|file| {
            let p = repo_root().join("configs/svd").join(file);
            std::fs::read_to_string(p).ok()
        });

        let uart_tx = Arc::new(Mutex::new(Vec::new()));
        let uart_rx = Arc::new(Mutex::new(VecDeque::from(*b"OK")));
        let spi_tx = Arc::new(Mutex::new(Vec::new()));
        let i2c_writes = Arc::new(Mutex::new(Vec::new()));
        let oled_latest_frame = Arc::new(Mutex::new(None));
        let led_on = Arc::new(Mutex::new(false));
        let gpio_log = Arc::new(Mutex::new(Vec::new()));

        let mut devices = BoardDevices::default();
        devices.uarts.insert(
            preset.uart_name().to_string(),
            Box::new(CaptureUart {
                tx: uart_tx.clone(),
                rx: uart_rx.clone(),
            }),
        );
        devices.spi_slaves.insert(
            preset.spi_name().to_string(),
            Box::new(LoopbackSpi {
                tx: spi_tx.clone(),
                xor_mask: 0xFF,
            }),
        );

        let ssd1306 = preset.i2c_name().map(|name| {
            let disp = Arc::new(Mutex::new(Ssd1306I2c::new(
                OLED_WIDTH as u16,
                OLED_HEIGHT as u16,
                name.to_string(),
                0x3C,
            )));
            devices.i2c_slaves.insert(
                name.to_string(),
                Box::new(SharedSsd1306 {
                    inner: disp.clone(),
                    writes: i2c_writes.clone(),
                    latest_frame: oled_latest_frame.clone(),
                }),
            );
            disp
        });

        devices
            .gpio_listeners
            .entry(preset.gpio_name().to_string())
            .or_default()
            .push((
                None,
                Box::new(CaptureGpio {
                    led_pin: preset.led_pin(),
                    led_on: led_on.clone(),
                    log: gpio_log.clone(),
                }),
            ));

        let (mut machine, handles) =
            SocBuilder::build_with_engine(&config, svd_xml.as_deref(), devices, CpuEngine::Interp)?;

        let fw_path = repo_root().join(preset.fw_rel_path());
        let default_load = parse_u64_addr(&config.entry_addr)?;
        let image = FirmwareLoader::load_file(&fw_path, default_load)?;
        for seg in image.segments() {
            machine
                .address_space_mut()
                .load_bytes(seg.load_address, &seg.bytes)?;
        }
        if config.arch == SocArchConfig::Riscv32
            && let Some(ep) = image.entry_point()
        {
            machine.set_entry_addr(ep);
        }

        let mut host = Self {
            preset,
            machine,
            handles,
            uart_tx,
            uart_rx,
            spi_tx,
            i2c_writes,
            ssd1306,
            oled_latest_frame,
            led_on,
            gpio_log,
            button_pressed: true,
            telemetry: Telemetry::default(),
        };
        host.set_button(true);
        host.machine.reset()?;
        host.refresh_telemetry("READY");
        Ok(host)
    }

    /// Resets the machine, clears captured bus logs, and re-seeds `"OK"` into UART RX.
    pub fn reset(&mut self) -> Result<(), String> {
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
        if let Some(disp) = &self.ssd1306
            && let Ok(mut d) = disp.lock()
        {
            d.reset();
        }
        if let Ok(mut slot) = self.oled_latest_frame.lock() {
            *slot = None;
        }
        self.set_button(self.button_pressed);
        self.machine.reset()?;
        self.telemetry.oled_rgba = blank_oled_rgba();
        self.telemetry.oled_rev = self.telemetry.oled_rev.wrapping_add(1);
        self.refresh_telemetry("READY");
        Ok(())
    }

    /// Drives the preset's input button pin (`PA2` on STM32, `GPIO3` on ESP32).
    pub fn set_button(&mut self, pressed: bool) {
        self.button_pressed = pressed;
        let port = self.preset.gpio_name();
        let pin = self.preset.button_pin();
        if let Some(h) = self.handles.stm32_gpio_inputs.get(port) {
            h.set_pin(pin, pressed);
        }
        if let Some(h) = self.handles.esp32_gpio_inputs.get(port) {
            h.set_pin(pin, pressed);
        }
    }

    /// Enqueues incoming UART RX bytes for the firmware to read.
    pub fn send_uart_rx(&mut self, bytes: &[u8]) {
        if let Ok(mut rx) = self.uart_rx.lock() {
            rx.extend(bytes);
        }
    }

    /// Advances the emulator by up to `max_insns` instructions and returns whether it should keep running.
    pub fn step_batch(&mut self, max_insns: u64) -> bool {
        match self.machine.run_insns_with_reason(max_insns) {
            Ok((_insns, reason)) => {
                let (label, keep_running) = match reason {
                    StopReason::Wfi => ("WFI", false),
                    StopReason::Halted => ("HALTED", false),
                    StopReason::Fault(err) => {
                        self.refresh_telemetry(&format!("FAULT: {err}"));
                        return false;
                    }
                    StopReason::BudgetReached | StopReason::MmioStop => ("RUNNING", true),
                };
                self.refresh_telemetry(label);
                keep_running
            }
            Err(err) => {
                self.refresh_telemetry(&format!("ERR: {err}"));
                false
            }
        }
    }

    /// Runs the firmware for a bounded batch so scenes render completed HAL output cleanly.
    pub fn run_demo_to_pass(&mut self) {
        for _ in 0..40 {
            let keep = self.step_batch(500_000);
            if !keep || self.telemetry.uart_text.contains(":PASS") {
                break;
            }
        }
        if self.telemetry.uart_text.contains(":PASS") {
            self.telemetry.stop_label = "PASS".to_string();
        }
    }

    fn refresh_telemetry(&mut self, stop_label: &str) {
        self.telemetry.pc = self.machine.pc() as u32;
        self.telemetry.sp = self.machine.sp() as u32;
        let base_reg = if self.preset.is_riscv() { 10 } else { 0 };
        for i in 0..4u32 {
            self.telemetry.regs[i as usize] =
                self.machine.read_reg(base_reg + i).unwrap_or(0) as u32;
        }
        self.telemetry.total_insns = self.machine.total_insns();
        self.telemetry.virtual_time_us = self.machine.now_ps() / 1_000_000;
        self.telemetry.cpu_hz = self.machine.clocks().hz("cpu");
        self.telemetry.stop_label = stop_label.to_string();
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
                        // Crisp cyan-tinted OLED emitter pixel.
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

fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if manifest.join("configs/soc").exists() {
        manifest
    } else {
        manifest.join("../..")
    }
}

fn resolve_soc_path(soc: &str) -> Result<PathBuf, String> {
    let root = repo_root().join("configs/soc");
    let filename = format!("{soc}.json");
    for sub in ["", "stm32f1", "stm32f4", "stm32g4", "esp32"] {
        let candidate = if sub.is_empty() {
            root.join(&filename)
        } else {
            root.join(sub).join(&filename)
        };
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "SoC manifest '{soc}' not found under '{}'",
        root.display()
    ))
}
