//! Reusable board-level peripheral models for `rsemu`.
//!
//! All peripherals interact with MCUs strictly through `rsemu-core` bus traits
//! (`SpiSlave`, `I2cSlave`, `UartDevice`, `GpioListener`, `ParallelDevice`,
//! `AnalogSource`) without depending on vendor IPs, CPU backends, or MMIO maps.
//! The crate is pure Rust, zero-`unsafe`, and builds for `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub mod display;
pub mod i2c;
pub mod input;
pub mod led;
pub mod links;
pub mod rf;
pub mod shared;
pub mod spi;
pub mod ssd1306;
pub mod uart;

pub use display::{St7789, St7789Core};
pub use i2c::{I2cBusMux, I2cEeprom, Tmp102};
pub use input::{Button, Potentiometer, PotentiometerHandle};
pub use led::{Led, LedHandle};
pub use links::{
    CanBusConfig, CanBusEndpoint, CanBusStats, GpioWire, GpioWireHandle, GpioWireStats,
    UartCrossLink, UartLinkConfig, UartLinkEndpoint, UartLinkStats, VirtualCanBus,
};
pub use rf::{
    Nrf24Config, Nrf24Handle, Nrf24l01, RfCaptureOutcome, RfCaptureRecord, RfMedium,
    RfMediumConfig, RfMediumStats, RfModulation, RfPacket, RfPosition, Sx1262, Sx1262Config,
    Sx1262Handle, Sx1280, Sx1280Config, Sx1280Handle, TransparentRadio, TransparentRadioConfig,
};
pub use shared::SharedDevice;
pub use spi::{LoopbackSpi, LoopbackSpiHandle, SpiBusMux, SpiFlash};
pub use ssd1306::{Ssd1306Core, Ssd1306I2c};
pub use uart::{VirtualUart, VirtualUartHandle};

/// Declarative mapping to a single MCU GPIO pin (e.g. port `"A"`, pin `4`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinMapping {
    /// GPIO port letter or label (e.g. `"A"`, `"B"`).
    pub port: String,
    /// Pin index within the port (`0..=15` on STM32, etc.).
    pub pin: u8,
}

impl PinMapping {
    /// Creates a new pin mapping from a port string and pin number.
    pub fn new(port: impl Into<String>, pin: u8) -> Self {
        Self {
            port: port.into(),
            pin,
        }
    }

    /// Returns the trimmed, uppercased leading port character, if any.
    pub fn normalized_port(&self) -> Option<char> {
        self.port
            .trim()
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
    }

    /// Returns `true` if `(port, pin)` matches this mapping (case-insensitive port).
    pub fn matches(&self, port: char, pin: u8) -> bool {
        self.pin == pin && self.normalized_port() == Some(port.to_ascii_uppercase())
    }
}

/// Declarative board peripheral configuration aligned with `apps/rsemu-ui/doc/design.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PeripheralConfig {
    /// ST7789 TFT display connected over SPI + DC (+ optional CS/RES).
    #[serde(rename = "st7789_spi", alias = "st7789")]
    St7789Spi {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
        /// MCU SPI bus name (e.g. `"SPI1"`).
        #[serde(alias = "bus")]
        spi: String,
        /// Optional active-low chip-select GPIO pin.
        #[serde(default)]
        cs: Option<PinMapping>,
        /// Data/command (DC/RS) GPIO pin.
        dc: PinMapping,
        /// Optional active-low hardware reset GPIO pin.
        #[serde(default)]
        res: Option<PinMapping>,
    },
    /// ST7789 TFT display connected over a parallel FSMC/FMC bus.
    #[serde(rename = "st7789_fsmc")]
    St7789Fsmc {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
        /// MCU parallel bus name (e.g. `"FSMC"`).
        #[serde(alias = "bus")]
        fsmc: String,
    },
    /// Indicator LED wired to a GPIO output pin.
    #[serde(rename = "led")]
    Led {
        /// Optional human-readable identifier (e.g. `"LED1"`).
        #[serde(default, alias = "name")]
        id: Option<String>,
        /// GPIO pin driving the LED.
        pin: PinMapping,
        /// If `true`, driving the pin LOW turns the LED on.
        #[serde(default = "default_true")]
        active_low: bool,
    },
    /// SSD1306 monochrome OLED display on an I2C bus.
    #[serde(rename = "ssd1306_i2c", alias = "ssd1306")]
    Ssd1306I2c {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
        /// MCU I2C bus name (e.g. `"I2C1"`).
        #[serde(alias = "bus")]
        i2c: String,
        /// 7-bit I2C slave address (typically `0x3C` or `0x3D`).
        #[serde(default = "default_ssd1306_addr")]
        address: u8,
    },
    /// Bidirectional UART console attached to a USART/UART peripheral.
    #[serde(rename = "uart", alias = "uart_console")]
    Uart {
        /// MCU UART/USART peripheral name (e.g. `"USART1"`).
        #[serde(alias = "bus")]
        usart: String,
        /// Optional TX GPIO pin annotation.
        #[serde(default)]
        tx: Option<PinMapping>,
        /// Optional RX GPIO pin annotation.
        #[serde(default)]
        rx: Option<PinMapping>,
        /// Nominal baud rate for UI display.
        #[serde(default = "default_baud")]
        baud: u32,
    },
    /// Momentary push-button connected to a GPIO input pin.
    #[serde(rename = "button")]
    Button {
        /// Human-readable identifier (e.g. `"KEY1"`).
        #[serde(alias = "name")]
        id: String,
        /// GPIO pin sampled by firmware.
        pin: PinMapping,
        /// If `true` (pull-up), pressing pulls the pin LOW.
        #[serde(default = "default_true")]
        active_low: bool,
    },
    /// Single-axis analog potentiometer wired to an ADC channel.
    #[serde(rename = "potentiometer")]
    Potentiometer {
        /// Human-readable identifier.
        #[serde(alias = "name")]
        id: String,
        /// GPIO pin mapped to the ADC channel.
        pin: PinMapping,
        /// ADC peripheral name (e.g. `"ADC1"`).
        #[serde(default = "default_adc1")]
        adc: String,
        /// UI orientation hint (`"horizontal"` or `"vertical"`).
        #[serde(default = "default_horizontal")]
        orientation: String,
    },
    /// Two-axis analog joystick wired to two ADC channels.
    #[serde(rename = "joystick")]
    Joystick {
        /// Human-readable identifier.
        #[serde(alias = "name")]
        id: String,
        /// X-axis GPIO pin.
        pin_x: PinMapping,
        /// Y-axis GPIO pin.
        pin_y: PinMapping,
        /// X-axis ADC peripheral name.
        #[serde(default = "default_adc1")]
        adc_x: String,
        /// Y-axis ADC peripheral name.
        #[serde(default = "default_adc1")]
        adc_y: String,
    },
    /// SPI loopback slave for bus verification.
    #[serde(rename = "spi_loopback")]
    SpiLoopback {
        /// MCU SPI bus name (e.g. `"SPI1"`).
        #[serde(alias = "bus")]
        spi: String,
        /// Optional active-low chip-select pin.
        #[serde(default)]
        cs: Option<PinMapping>,
        /// Bitwise XOR mask applied to echoed bytes.
        #[serde(default)]
        xor_mask: u8,
    },
    /// W25Qxx-compatible SPI NOR flash memory.
    #[serde(rename = "spi_flash")]
    SpiFlash {
        /// MCU SPI bus name (e.g. `"SPI1"`).
        #[serde(alias = "bus")]
        spi: String,
        /// Optional active-low chip-select pin.
        #[serde(default)]
        cs: Option<PinMapping>,
        /// Flash capacity in bytes.
        #[serde(default = "default_flash_size")]
        size_bytes: usize,
    },
    /// 24Cxx-compatible I2C EEPROM memory.
    #[serde(rename = "i2c_eeprom")]
    I2cEeprom {
        /// MCU I2C bus name (e.g. `"I2C1"`).
        #[serde(alias = "bus")]
        i2c: String,
        /// 7-bit I2C slave address.
        #[serde(default = "default_eeprom_addr")]
        address: u8,
        /// EEPROM capacity in bytes.
        #[serde(default = "default_eeprom_size")]
        size_bytes: usize,
    },
    /// TI TMP102 I2C temperature sensor.
    #[serde(rename = "tmp102")]
    Tmp102 {
        /// MCU I2C bus name (e.g. `"I2C1"`).
        #[serde(alias = "bus")]
        i2c: String,
        /// 7-bit I2C slave address.
        #[serde(default = "default_tmp102_addr")]
        address: u8,
    },
    /// Escape hatch for peripheral types declared outside this crate.
    #[serde(rename = "custom")]
    Custom {
        /// User-defined type name (e.g. `"my_sensor"`).
        type_name: String,
        /// Arbitrary key-value parameters from JSON/TOML.
        #[serde(default)]
        params: HashMap<String, String>,
    },
}

fn default_true() -> bool {
    true
}

fn default_ssd1306_addr() -> u8 {
    0x3C
}

fn default_baud() -> u32 {
    115_200
}

fn default_adc1() -> String {
    "ADC1".to_string()
}

fn default_horizontal() -> String {
    "horizontal".to_string()
}

fn default_flash_size() -> usize {
    1024 * 1024
}

fn default_eeprom_addr() -> u8 {
    0x50
}

fn default_eeprom_size() -> usize {
    256
}

fn default_tmp102_addr() -> u8 {
    0x48
}
