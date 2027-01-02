//! Declarative board configuration, 10 backend-aligned peripheral kinds, pin conflict detection,
//! and `configs/boards/*.json` board store management.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Category grouping shown in the Board Editor's left peripheral library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeripheralCategory {
    Display,
    Input,
    SensorStorage,
    Communication,
    Wireless,
}

impl PeripheralCategory {
    pub const ALL: [Self; 5] = [
        Self::Display,
        Self::Input,
        Self::SensorStorage,
        Self::Communication,
        Self::Wireless,
    ];
}

/// All 15 real board-level peripherals modeled in `rsemu-peripherals` / `rsemu-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeripheralKind {
    Ssd1306,
    St7789,
    Led,
    Button,
    RotaryEncoder,
    AdcPot,
    UartConsole,
    SpiFlash,
    SpiLoopback,
    Tmp102,
    I2cEeprom,
    Nrf24l01,
    Sx1262,
    Sx1280,
    TransparentRadio,
}

impl PeripheralKind {
    pub const ALL: [Self; 15] = [
        Self::Ssd1306,
        Self::St7789,
        Self::Led,
        Self::Button,
        Self::RotaryEncoder,
        Self::AdcPot,
        Self::Tmp102,
        Self::I2cEeprom,
        Self::SpiFlash,
        Self::UartConsole,
        Self::SpiLoopback,
        Self::Nrf24l01,
        Self::Sx1262,
        Self::Sx1280,
        Self::TransparentRadio,
    ];

    pub const fn category(self) -> PeripheralCategory {
        match self {
            Self::Ssd1306 | Self::St7789 | Self::Led => PeripheralCategory::Display,
            Self::Button | Self::RotaryEncoder | Self::AdcPot => PeripheralCategory::Input,
            Self::Tmp102 | Self::I2cEeprom | Self::SpiFlash => PeripheralCategory::SensorStorage,
            Self::UartConsole | Self::SpiLoopback => PeripheralCategory::Communication,
            Self::Nrf24l01 | Self::Sx1262 | Self::Sx1280 | Self::TransparentRadio => {
                PeripheralCategory::Wireless
            }
        }
    }

    pub const fn title_zh(self) -> &'static str {
        match self {
            Self::Ssd1306 => "SSD1306 OLED",
            Self::St7789 => "ST7789 / ILI9341 彩屏",
            Self::Led => "LED 指示灯",
            Self::Button => "按键 Button",
            Self::RotaryEncoder => "KY-040 旋钮",
            Self::AdcPot => "ADC 电位器",
            Self::UartConsole => "UART 串口",
            Self::SpiFlash => "SPI Flash",
            Self::SpiLoopback => "SPI 回环从机",
            Self::Tmp102 => "TMP102 温度计",
            Self::I2cEeprom => "I2C EEPROM",
            Self::Nrf24l01 => "nRF24L01+ 2.4G",
            Self::Sx1262 => "SX1262 LoRa",
            Self::Sx1280 => "SX1280 ELRS 2.4G",
            Self::TransparentRadio => "串口透传电台",
        }
    }

    pub const fn title_en(self) -> &'static str {
        match self {
            Self::Ssd1306 => "SSD1306 OLED",
            Self::St7789 => "ST7789 / ILI9341 TFT",
            Self::Led => "LED Indicator",
            Self::Button => "Push Button",
            Self::RotaryEncoder => "KY-040 Encoder",
            Self::AdcPot => "ADC Potentiometer",
            Self::UartConsole => "UART Console",
            Self::SpiFlash => "SPI Flash",
            Self::SpiLoopback => "SPI Loopback",
            Self::Tmp102 => "TMP102 Temp",
            Self::I2cEeprom => "I2C EEPROM",
            Self::Nrf24l01 => "nRF24L01+ 2.4G",
            Self::Sx1262 => "SX1262 LoRa",
            Self::Sx1280 => "SX1280 ELRS 2.4G",
            Self::TransparentRadio => "Transparent Radio",
        }
    }
}

/// One declaratively wired peripheral instance on a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeripheralBinding {
    pub id: u32,
    pub kind: PeripheralKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tertiary_pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<u8>,
    #[serde(default)]
    pub active_high: bool,
    #[serde(default)]
    pub pull_up: bool,
    #[serde(default)]
    pub baud: u32,
    #[serde(default)]
    pub xor_mask: u8,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub width: u16,
    #[serde(default)]
    pub height: u16,
    #[serde(default)]
    pub size_kb: u32,
    #[serde(default)]
    pub freq_mhz: u32,
    #[serde(default)]
    pub net_id: u8,
}

impl PeripheralBinding {
    /// Returns every `(pin_name, role_label)` claimed by this peripheral for conflict detection.
    pub fn claimed_pins(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        match self.kind {
            PeripheralKind::Led => {
                if let Some(p) = &self.pin {
                    out.push((p.clone(), format!("{}.LED", self.name)));
                }
            }
            PeripheralKind::Button => {
                if let Some(p) = &self.pin {
                    out.push((p.clone(), format!("{}.SW", self.name)));
                }
            }
            PeripheralKind::RotaryEncoder => {
                if let Some(clk) = &self.pin {
                    out.push((clk.clone(), format!("{}.CLK", self.name)));
                }
                if let Some(dt) = &self.secondary_pin {
                    out.push((dt.clone(), format!("{}.DT", self.name)));
                }
                if let Some(sw) = &self.tertiary_pin {
                    out.push((sw.clone(), format!("{}.SW", self.name)));
                }
            }
            PeripheralKind::AdcPot => {
                if let Some(p) = &self.pin {
                    out.push((p.clone(), format!("{}.ADC", self.name)));
                }
            }
            PeripheralKind::Ssd1306 | PeripheralKind::Tmp102 | PeripheralKind::I2cEeprom => {
                // I2C devices share SCL/SDA legally as long as their 7-bit addresses differ;
                // only report conflicts with non-I2C peripherals or identical I2C addresses.
                let tag = format!(
                    "{}@0x{:02X}",
                    self.bus.as_deref().unwrap_or("I2C"),
                    self.address.unwrap_or(0x3C)
                );
                if let Some(scl) = &self.pin {
                    out.push((scl.clone(), format!("I2C_SHARED:{tag}:SCL")));
                }
                if let Some(sda) = &self.secondary_pin {
                    out.push((sda.clone(), format!("I2C_SHARED:{tag}:SDA")));
                }
            }
            PeripheralKind::St7789 => {
                if let Some(cs) = &self.pin {
                    out.push((cs.clone(), format!("{}.CS", self.name)));
                }
                if let Some(dc) = &self.secondary_pin {
                    out.push((dc.clone(), format!("{}.DC", self.name)));
                }
                if let Some(rst) = &self.tertiary_pin {
                    out.push((rst.clone(), format!("{}.RST", self.name)));
                }
            }
            PeripheralKind::UartConsole => {
                if let Some(tx) = &self.pin {
                    out.push((tx.clone(), format!("{}.TX", self.name)));
                }
                if let Some(rx) = &self.secondary_pin {
                    out.push((rx.clone(), format!("{}.RX", self.name)));
                }
            }
            PeripheralKind::SpiFlash | PeripheralKind::SpiLoopback => {
                if let Some(cs) = &self.pin {
                    out.push((cs.clone(), format!("{}.CS", self.name)));
                }
                if let Some(sck) = &self.secondary_pin {
                    out.push((sck.clone(), format!("SPI_CLK:{}.SCK", self.name)));
                }
            }
            PeripheralKind::Nrf24l01 => {
                if let Some(csn) = &self.pin {
                    out.push((csn.clone(), format!("{}.CSN", self.name)));
                }
                if let Some(ce) = &self.secondary_pin {
                    out.push((ce.clone(), format!("{}.CE", self.name)));
                }
                if let Some(irq) = &self.tertiary_pin {
                    out.push((irq.clone(), format!("{}.IRQ", self.name)));
                }
            }
            PeripheralKind::Sx1262 | PeripheralKind::Sx1280 => {
                if let Some(csn) = &self.pin {
                    out.push((csn.clone(), format!("{}.CSN", self.name)));
                }
                if let Some(dio1) = &self.secondary_pin {
                    out.push((dio1.clone(), format!("{}.DIO1", self.name)));
                }
                if let Some(rst) = &self.tertiary_pin {
                    out.push((rst.clone(), format!("{}.RST", self.name)));
                }
            }
            PeripheralKind::TransparentRadio => {
                if let Some(tx) = &self.pin {
                    out.push((tx.clone(), format!("{}.TX", self.name)));
                }
                if let Some(rx) = &self.secondary_pin {
                    out.push((rx.clone(), format!("{}.RX", self.name)));
                }
            }
        }
        out
    }

    /// Parses the numeric pin index from names like `"PA1"`, `"PB6"`, `"GPIO8"`.
    pub fn pin_index(pin: &str) -> Option<u8> {
        let digits: String = pin
            .chars()
            .rev()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        digits.parse::<u8>().ok()
    }

    /// Returns the GPIO port name (`"GPIOA"`, `"GPIOB"`, or `"GPIO"` for ESP32).
    pub fn gpio_port(pin: &str) -> &'static str {
        if let Some(rest) = pin.strip_prefix('P') {
            match rest.chars().next() {
                Some('A') => "GPIOA",
                Some('B') => "GPIOB",
                Some('C') => "GPIOC",
                Some('D') => "GPIOD",
                _ => "GPIOA",
            }
        } else {
            "GPIO"
        }
    }
}

/// Serializable board configuration persisted under `configs/boards/<name>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardConfig {
    pub name: String,
    pub soc: String,
    pub firmware: String,
    pub peripherals: Vec<PeripheralBinding>,
    pub probes: Vec<String>,
}

/// Metadata entry for a board listed in the `板子` (`Boards`) catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardListItem {
    pub path: PathBuf,
    pub config: BoardConfig,
    pub conflict_count: usize,
}

impl BoardConfig {
    /// Returns `true` if this board targets a RISC-V SoC (e.g. ESP32-C3 / ESP32-C6).
    pub fn is_riscv(&self) -> bool {
        self.soc.to_ascii_lowercase().starts_with("esp32")
    }

    /// Creates a ready-to-run reference board for STM32 or ESP32 families.
    pub fn default_for(soc: &str, firmware: &str, is_riscv: bool) -> Self {
        let mut cfg = Self {
            name: format!("{soc}-devkit"),
            soc: soc.to_string(),
            firmware: firmware.to_string(),
            peripherals: Vec::new(),
            probes: if is_riscv {
                vec![
                    "GPIO8".to_string(),
                    "GPIO3".to_string(),
                    "GPIO5".to_string(),
                    "GPIO21".to_string(),
                ]
            } else {
                vec![
                    "PA1".to_string(),
                    "PA2".to_string(),
                    "PB6".to_string(),
                    "PA9".to_string(),
                ]
            },
        };

        if !soc.starts_with("esp32c6") {
            cfg.add_peripheral(PeripheralKind::Ssd1306, is_riscv);
        }
        cfg.add_peripheral(PeripheralKind::Led, is_riscv);
        cfg.add_peripheral(PeripheralKind::Button, is_riscv);
        if !is_riscv {
            cfg.add_peripheral(PeripheralKind::AdcPot, false);
        }
        cfg.add_peripheral(PeripheralKind::UartConsole, is_riscv);
        cfg.add_peripheral(PeripheralKind::SpiLoopback, is_riscv);
        cfg
    }

    pub fn next_id(&self) -> u32 {
        self.peripherals
            .iter()
            .map(|p| p.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    pub fn add_peripheral(&mut self, kind: PeripheralKind, is_riscv: bool) -> u32 {
        let id = self.next_id();
        let used_led = self
            .peripherals
            .iter()
            .filter(|p| p.kind == PeripheralKind::Led)
            .count();
        let binding = match kind {
            PeripheralKind::Ssd1306 => PeripheralBinding {
                id,
                kind,
                name: format!("OLED{id}"),
                bus: Some(if is_riscv { "I2C0" } else { "I2C1" }.to_string()),
                pin: Some(if is_riscv { "GPIO5" } else { "PB6" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB7" }.to_string()),
                tertiary_pin: None,
                address: Some(0x3C),
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: "cyan".to_string(),
                width: 128,
                height: 64,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::St7789 => PeripheralBinding {
                id,
                kind,
                name: format!("TFT{id}"),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO10" } else { "PB0" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB1" }.to_string()),
                tertiary_pin: Some(if is_riscv { "GPIO5" } else { "PB2" }.to_string()),
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 240,
                height: 320,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::Led => PeripheralBinding {
                id,
                kind,
                name: format!("LED{}", used_led + 1),
                bus: None,
                pin: Some(
                    if is_riscv {
                        if used_led == 0 { "GPIO8" } else { "GPIO9" }
                    } else if used_led == 0 {
                        "PA1"
                    } else {
                        "PA3"
                    }
                    .to_string(),
                ),
                secondary_pin: None,
                tertiary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: if used_led == 0 { "green" } else { "red" }.to_string(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::Button => PeripheralBinding {
                id,
                kind,
                name: format!("KEY{id}"),
                bus: None,
                pin: Some(if is_riscv { "GPIO3" } else { "PA2" }.to_string()),
                secondary_pin: None,
                tertiary_pin: None,
                address: None,
                active_high: true,
                pull_up: true,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::RotaryEncoder => PeripheralBinding {
                id,
                kind,
                name: format!("ENC{id}"),
                bus: None,
                pin: Some(if is_riscv { "GPIO18" } else { "PB0" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO19" } else { "PB1" }.to_string()),
                tertiary_pin: Some(if is_riscv { "GPIO20" } else { "PB2" }.to_string()),
                address: None,
                active_high: false,
                pull_up: true,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::AdcPot => PeripheralBinding {
                id,
                kind,
                name: format!("POT{id}"),
                bus: Some("ADC1".to_string()),
                pin: Some(if is_riscv { "GPIO0" } else { "PA0" }.to_string()),
                secondary_pin: None,
                tertiary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::UartConsole => PeripheralBinding {
                id,
                kind,
                name: if is_riscv { "UART0" } else { "USART1" }.to_string(),
                bus: Some(if is_riscv { "UART0" } else { "USART1" }.to_string()),
                pin: Some(if is_riscv { "GPIO21" } else { "PA9" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO20" } else { "PA10" }.to_string()),
                tertiary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 115_200,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::SpiFlash => PeripheralBinding {
                id,
                kind,
                name: format!("FLASH{id}"),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO2" } else { "PB12" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO6" } else { "PA5" }.to_string()),
                tertiary_pin: None,
                address: None,
                active_high: false,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 4096,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::SpiLoopback => PeripheralBinding {
                id,
                kind,
                name: if is_riscv { "SPI2" } else { "SPI1" }.to_string(),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO10" } else { "PA4" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO6" } else { "PA5" }.to_string()),
                tertiary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0xFF,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::Tmp102 => PeripheralBinding {
                id,
                kind,
                name: format!("TMP{id}"),
                bus: Some(if is_riscv { "I2C0" } else { "I2C1" }.to_string()),
                pin: Some(if is_riscv { "GPIO5" } else { "PB6" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB7" }.to_string()),
                tertiary_pin: None,
                address: Some(0x48),
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::I2cEeprom => PeripheralBinding {
                id,
                kind,
                name: format!("EEPROM{id}"),
                bus: Some(if is_riscv { "I2C0" } else { "I2C1" }.to_string()),
                pin: Some(if is_riscv { "GPIO5" } else { "PB6" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB7" }.to_string()),
                tertiary_pin: None,
                address: Some(0x50),
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 32,
                freq_mhz: 0,
                net_id: 0,
            },
            PeripheralKind::Nrf24l01 => PeripheralBinding {
                id,
                kind,
                name: format!("NRF24_{id}"),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO10" } else { "PA4" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB0" }.to_string()),
                tertiary_pin: Some(if is_riscv { "GPIO5" } else { "PB1" }.to_string()),
                address: None,
                active_high: false,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 2402,
                net_id: 0,
            },
            PeripheralKind::Sx1262 => PeripheralBinding {
                id,
                kind,
                name: format!("SX1262_{id}"),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO10" } else { "PB12" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB1" }.to_string()),
                tertiary_pin: Some(if is_riscv { "GPIO5" } else { "PB2" }.to_string()),
                address: None,
                active_high: false,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 915,
                net_id: 0,
            },
            PeripheralKind::Sx1280 => PeripheralBinding {
                id,
                kind,
                name: format!("SX1280_{id}"),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO10" } else { "PB12" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB1" }.to_string()),
                tertiary_pin: Some(if is_riscv { "GPIO5" } else { "PB2" }.to_string()),
                address: None,
                active_high: false,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 2440,
                net_id: 0,
            },
            PeripheralKind::TransparentRadio => PeripheralBinding {
                id,
                kind,
                name: format!("RADIO{id}"),
                bus: Some(if is_riscv { "UART1" } else { "USART2" }.to_string()),
                pin: Some(if is_riscv { "GPIO4" } else { "PA2" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO5" } else { "PA3" }.to_string()),
                tertiary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 64_000,
                xor_mask: 0,
                color: String::new(),
                width: 0,
                height: 0,
                size_kb: 0,
                freq_mhz: 915,
                net_id: 25,
            },
        };
        self.peripherals.push(binding);
        id
    }

    pub fn remove_peripheral(&mut self, id: u32) {
        self.peripherals.retain(|p| p.id != id);
    }

    pub fn move_peripheral(&mut self, id: u32, delta: isize) {
        let Some(pos) = self.peripherals.iter().position(|p| p.id == id) else {
            return;
        };
        let target = (pos as isize + delta)
            .clamp(0, self.peripherals.len().saturating_sub(1) as isize)
            as usize;
        if target != pos {
            self.peripherals.swap(pos, target);
        }
    }

    pub fn save_json(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize board: {e}"))?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
        fs::write(path, json)
            .map_err(|e| format!("failed to write board '{}': {e}", path.display()))
    }

    pub fn load_json(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read board '{}': {e}", path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse board '{}': {e}", path.display()))
    }
}

/// Scans `configs/boards/*.json`, seeding 2 starter boards if empty.
pub fn list_boards(repo_root: &Path) -> Vec<BoardListItem> {
    let dir = repo_root.join("configs/boards");
    let mut items = read_boards_in(&dir);
    if items.is_empty() {
        let stm32 = BoardConfig::default_for(
            "stm32f407",
            "firmware-tests/stm32/hal-stm32f4/target/thumbv7em-none-eabihf/release/hal-stm32f4",
            false,
        );
        let esp32 = BoardConfig::default_for(
            "esp32c3",
            "firmware-tests/esp32/hal-esp32c3/target/riscv32imc-unknown-none-elf/release/hal-esp32c3",
            true,
        );
        let _ = stm32.save_json(&dir.join("stm32f407-devkit.json"));
        let _ = esp32.save_json(&dir.join("esp32c3-devkit.json"));
        items = read_boards_in(&dir);
    }
    items
}

fn read_boards_in(dir: &Path) -> Vec<BoardListItem> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read.filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(config) = BoardConfig::load_json(&path)
        {
            let conflict_count = detect_conflicts(&config.peripherals).len();
            out.push(BoardListItem {
                path,
                config,
                conflict_count,
            });
        }
    }
    out.sort_by(|a, b| a.config.name.cmp(&b.config.name));
    out
}

pub fn delete_board_file(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("failed to delete '{}': {e}", path.display()))
}

/// Detects genuine pin conflicts while allowing multiple I2C slaves with distinct addresses on the same SCL/SDA
/// and multiple SPI slaves sharing SCK with distinct CS pins.
pub fn detect_conflicts(peripherals: &[PeripheralBinding]) -> HashMap<String, Vec<String>> {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for p in peripherals {
        for (pin, role) in p.claimed_pins() {
            owners.entry(pin).or_default().push(role);
        }
    }

    let mut conflicts = HashMap::new();
    for (pin, roles) in owners {
        if roles.len() <= 1 {
            continue;
        }
        // Multiple SPI slaves sharing SCK is valid.
        if roles.iter().all(|r| r.starts_with("SPI_CLK:")) {
            continue;
        }
        // Multiple I2C devices sharing SCL/SDA is valid if all bus+address tags are distinct.
        if roles.iter().all(|r| r.starts_with("I2C_SHARED:")) {
            let mut unique: Vec<&str> = roles.iter().map(String::as_str).collect();
            unique.sort_unstable();
            unique.dedup();
            if unique.len() == roles.len() {
                continue;
            }
        }
        let clean: Vec<String> = roles
            .into_iter()
            .map(|r| {
                r.strip_prefix("I2C_SHARED:")
                    .or_else(|| r.strip_prefix("SPI_CLK:"))
                    .unwrap_or(&r)
                    .to_string()
            })
            .collect();
        conflicts.insert(pin, clean);
    }
    conflicts
}

/// Available GPIO pin options for dropdown selectors.
pub fn gpio_options(is_riscv: bool) -> &'static [&'static str] {
    if is_riscv {
        &[
            "GPIO0", "GPIO1", "GPIO2", "GPIO3", "GPIO4", "GPIO5", "GPIO6", "GPIO7", "GPIO8",
            "GPIO9", "GPIO10", "GPIO18", "GPIO19", "GPIO20", "GPIO21",
        ]
    } else {
        &[
            "PA0", "PA1", "PA2", "PA3", "PA4", "PA5", "PA6", "PA7", "PA9", "PA10", "PB0", "PB1",
            "PB2", "PB6", "PB7", "PB8", "PB9", "PB10", "PB11", "PB12", "PC13",
        ]
    }
}

/// Bus-aware AF default pin pairs for real bus dropdown selectors.
pub fn bus_options(
    kind: PeripheralKind,
    is_riscv: bool,
) -> &'static [(&'static str, &'static str, &'static str)] {
    match (kind, is_riscv) {
        (PeripheralKind::Ssd1306 | PeripheralKind::Tmp102 | PeripheralKind::I2cEeprom, false) => &[
            ("I2C1", "PB6", "PB7"),
            ("I2C1", "PB8", "PB9"),
            ("I2C2", "PB10", "PB11"),
        ],
        (PeripheralKind::Ssd1306 | PeripheralKind::Tmp102 | PeripheralKind::I2cEeprom, true) => {
            &[("I2C0", "GPIO5", "GPIO4"), ("I2C0", "GPIO6", "GPIO7")]
        }
        (PeripheralKind::UartConsole | PeripheralKind::TransparentRadio, false) => &[
            ("USART1", "PA9", "PA10"),
            ("USART2", "PA2", "PA3"),
            ("USART3", "PB10", "PB11"),
        ],
        (PeripheralKind::UartConsole | PeripheralKind::TransparentRadio, true) => {
            &[("UART0", "GPIO21", "GPIO20"), ("UART1", "GPIO4", "GPIO5")]
        }
        (
            PeripheralKind::SpiLoopback
            | PeripheralKind::SpiFlash
            | PeripheralKind::St7789
            | PeripheralKind::Nrf24l01
            | PeripheralKind::Sx1262
            | PeripheralKind::Sx1280,
            false,
        ) => &[("SPI1", "PA4", "PA5"), ("SPI2", "PB12", "PB13")],
        (
            PeripheralKind::SpiLoopback
            | PeripheralKind::SpiFlash
            | PeripheralKind::St7789
            | PeripheralKind::Nrf24l01
            | PeripheralKind::Sx1262
            | PeripheralKind::Sx1280,
            true,
        ) => &[("SPI2", "GPIO10", "GPIO6"), ("SPI2", "GPIO7", "GPIO6")],
        (PeripheralKind::AdcPot, false) => &[("ADC1", "PA0", ""), ("ADC2", "PA1", "")],
        (PeripheralKind::AdcPot, true) => &[("ADC1", "GPIO0", ""), ("ADC1", "GPIO1", "")],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_shared_i2c_with_distinct_addresses_and_flags_gpio_conflicts() {
        let mut cfg = BoardConfig::default_for("stm32f407", "demo.elf", false);
        cfg.add_peripheral(PeripheralKind::Tmp102, false); // shares PB6/PB7 at 0x48 vs OLED 0x3C
        assert!(detect_conflicts(&cfg.peripherals).is_empty());

        if let Some(led) = cfg
            .peripherals
            .iter_mut()
            .find(|p| p.kind == PeripheralKind::Led)
        {
            led.pin = Some("PA4".to_string()); // conflicts with SPI1.CS
        }
        assert!(detect_conflicts(&cfg.peripherals).contains_key("PA4"));
    }

    #[test]
    fn board_config_roundtrips_json() {
        let cfg = BoardConfig::default_for("stm32f407", "demo.elf", false);
        let json = serde_json::to_string_pretty(&cfg).expect("serialize");
        let back: BoardConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(cfg, back);
    }
}
