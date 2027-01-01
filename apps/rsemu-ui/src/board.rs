//! Declarative board configuration, peripheral pin bindings, and real-time conflict detection.
//!
//! Mirrors the design in `apps/rsemu-ui/doc/design.md`: peripherals declare their bus and pin
//! bindings directly on each card (no drag-and-drop Bézier wires) and serialize cleanly to JSON.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Board-level peripheral categories supported by the workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeripheralKind {
    Ssd1306,
    Led,
    Button,
    AdcPot,
    UartConsole,
    SpiLoopback,
}

impl PeripheralKind {
    pub const ALL: [Self; 6] = [
        Self::Ssd1306,
        Self::Led,
        Self::Button,
        Self::AdcPot,
        Self::UartConsole,
        Self::SpiLoopback,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Ssd1306 => "SSD1306 OLED",
            Self::Led => "LED Indicator",
            Self::Button => "Push Button",
            Self::AdcPot => "ADC Potentiometer",
            Self::UartConsole => "UART Console",
            Self::SpiLoopback => "SPI Loopback",
        }
    }
}

/// One declaratively wired peripheral instance on the virtual board.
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
    pub address: Option<u8>,
    #[serde(default)]
    pub active_high: bool,
    #[serde(default)]
    pub pull_up: bool,
    #[serde(default)]
    pub baud: u32,
    #[serde(default)]
    pub xor_mask: u8,
}

impl PeripheralBinding {
    /// Returns every `(pin_name, role_label)` pair claimed by this peripheral for conflict checks.
    pub fn claimed_pins(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        match self.kind {
            PeripheralKind::Led => {
                if let Some(p) = &self.pin {
                    out.push((p.clone(), format!("{}.ANODE", self.name)));
                }
            }
            PeripheralKind::Button => {
                if let Some(p) = &self.pin {
                    out.push((p.clone(), format!("{}.SW", self.name)));
                }
            }
            PeripheralKind::AdcPot => {
                if let Some(p) = &self.pin {
                    out.push((p.clone(), format!("{}.OUT", self.name)));
                }
            }
            PeripheralKind::Ssd1306 => {
                if let Some(scl) = &self.pin {
                    out.push((scl.clone(), format!("{}.SCL", self.name)));
                }
                if let Some(sda) = &self.secondary_pin {
                    out.push((sda.clone(), format!("{}.SDA", self.name)));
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
            PeripheralKind::SpiLoopback => {
                if let Some(cs) = &self.pin {
                    out.push((cs.clone(), format!("{}.CS", self.name)));
                }
                if let Some(sck) = &self.secondary_pin {
                    out.push((sck.clone(), format!("{}.SCK", self.name)));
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

/// Serializable board configuration matching `design.md` §3.3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardConfig {
    pub name: String,
    pub soc: String,
    pub firmware: String,
    pub peripherals: Vec<PeripheralBinding>,
    pub probes: Vec<String>,
}

impl BoardConfig {
    /// Creates a ready-to-run reference board for STM32 or ESP32 families.
    pub fn default_for(soc: &str, firmware: &str, is_riscv: bool) -> Self {
        let peripherals = if is_riscv {
            let mut list = vec![
                PeripheralBinding {
                    id: 1,
                    kind: PeripheralKind::Led,
                    name: "LED1".to_string(),
                    bus: None,
                    pin: Some("GPIO8".to_string()),
                    secondary_pin: None,
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 0,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 2,
                    kind: PeripheralKind::Button,
                    name: "KEY1".to_string(),
                    bus: None,
                    pin: Some("GPIO3".to_string()),
                    secondary_pin: None,
                    address: None,
                    active_high: true,
                    pull_up: true,
                    baud: 0,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 3,
                    kind: PeripheralKind::UartConsole,
                    name: "UART0".to_string(),
                    bus: Some("UART0".to_string()),
                    pin: Some("GPIO21".to_string()),
                    secondary_pin: Some("GPIO20".to_string()),
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 115_200,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 4,
                    kind: PeripheralKind::SpiLoopback,
                    name: "SPI2".to_string(),
                    bus: Some("SPI2".to_string()),
                    pin: Some("GPIO10".to_string()),
                    secondary_pin: Some("GPIO6".to_string()),
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 0,
                    xor_mask: 0xFF,
                },
            ];
            if !soc.starts_with("esp32c6") {
                list.insert(
                    0,
                    PeripheralBinding {
                        id: 5,
                        kind: PeripheralKind::Ssd1306,
                        name: "OLED1".to_string(),
                        bus: Some("I2C0".to_string()),
                        pin: Some("GPIO5".to_string()),
                        secondary_pin: Some("GPIO4".to_string()),
                        address: Some(0x3C),
                        active_high: true,
                        pull_up: false,
                        baud: 0,
                        xor_mask: 0,
                    },
                );
            }
            list
        } else {
            vec![
                PeripheralBinding {
                    id: 1,
                    kind: PeripheralKind::Ssd1306,
                    name: "OLED1".to_string(),
                    bus: Some("I2C1".to_string()),
                    pin: Some("PB6".to_string()),
                    secondary_pin: Some("PB7".to_string()),
                    address: Some(0x3C),
                    active_high: true,
                    pull_up: false,
                    baud: 0,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 2,
                    kind: PeripheralKind::Led,
                    name: "LED1".to_string(),
                    bus: None,
                    pin: Some("PA1".to_string()),
                    secondary_pin: None,
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 0,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 3,
                    kind: PeripheralKind::Button,
                    name: "KEY1".to_string(),
                    bus: None,
                    pin: Some("PA2".to_string()),
                    secondary_pin: None,
                    address: None,
                    active_high: true,
                    pull_up: true,
                    baud: 0,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 4,
                    kind: PeripheralKind::AdcPot,
                    name: "POT1".to_string(),
                    bus: Some("ADC1".to_string()),
                    pin: Some("PA0".to_string()),
                    secondary_pin: None,
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 0,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 5,
                    kind: PeripheralKind::UartConsole,
                    name: "USART1".to_string(),
                    bus: Some("USART1".to_string()),
                    pin: Some("PA9".to_string()),
                    secondary_pin: Some("PA10".to_string()),
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 115_200,
                    xor_mask: 0,
                },
                PeripheralBinding {
                    id: 6,
                    kind: PeripheralKind::SpiLoopback,
                    name: "SPI1".to_string(),
                    bus: Some("SPI1".to_string()),
                    pin: Some("PA4".to_string()),
                    secondary_pin: Some("PA5".to_string()),
                    address: None,
                    active_high: true,
                    pull_up: false,
                    baud: 0,
                    xor_mask: 0xFF,
                },
            ]
        };

        let probes = if is_riscv {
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
        };

        Self {
            name: format!("{soc}-workbench"),
            soc: soc.to_string(),
            firmware: firmware.to_string(),
            peripherals,
            probes,
        }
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
        let binding = match kind {
            PeripheralKind::Led => PeripheralBinding {
                id,
                kind,
                name: format!("LED{id}"),
                bus: None,
                pin: Some(if is_riscv { "GPIO9" } else { "PA3" }.to_string()),
                secondary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
            },
            PeripheralKind::Button => PeripheralBinding {
                id,
                kind,
                name: format!("KEY{id}"),
                bus: None,
                pin: Some(if is_riscv { "GPIO2" } else { "PC13" }.to_string()),
                secondary_pin: None,
                address: None,
                active_high: true,
                pull_up: true,
                baud: 0,
                xor_mask: 0,
            },
            PeripheralKind::AdcPot => PeripheralBinding {
                id,
                kind,
                name: format!("ADC{id}"),
                bus: Some("ADC1".to_string()),
                pin: Some(if is_riscv { "GPIO0" } else { "PA0" }.to_string()),
                secondary_pin: None,
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
            },
            PeripheralKind::Ssd1306 => PeripheralBinding {
                id,
                kind,
                name: format!("OLED{id}"),
                bus: Some(if is_riscv { "I2C0" } else { "I2C1" }.to_string()),
                pin: Some(if is_riscv { "GPIO5" } else { "PB6" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO4" } else { "PB7" }.to_string()),
                address: Some(0x3C),
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0,
            },
            PeripheralKind::UartConsole => PeripheralBinding {
                id,
                kind,
                name: format!("UART{id}"),
                bus: Some(if is_riscv { "UART0" } else { "USART1" }.to_string()),
                pin: Some(if is_riscv { "GPIO21" } else { "PA9" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO20" } else { "PA10" }.to_string()),
                address: None,
                active_high: true,
                pull_up: false,
                baud: 115_200,
                xor_mask: 0,
            },
            PeripheralKind::SpiLoopback => PeripheralBinding {
                id,
                kind,
                name: format!("SPI{id}"),
                bus: Some(if is_riscv { "SPI2" } else { "SPI1" }.to_string()),
                pin: Some(if is_riscv { "GPIO10" } else { "PA4" }.to_string()),
                secondary_pin: Some(if is_riscv { "GPIO6" } else { "PA5" }.to_string()),
                address: None,
                active_high: true,
                pull_up: false,
                baud: 0,
                xor_mask: 0xFF,
            },
        };
        self.peripherals.push(binding);
        id
    }

    pub fn remove_peripheral(&mut self, id: u32) {
        self.peripherals.retain(|p| p.id != id);
    }

    pub fn to_pretty_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("failed to serialize board: {e}"))
    }

    pub fn save_json(&self, path: &Path) -> Result<(), String> {
        let json = self.to_pretty_json()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create dir '{}': {e}", parent.display()))?;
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

/// Maps each conflicting pin name to the list of peripheral role labels claiming it.
pub fn detect_conflicts(peripherals: &[PeripheralBinding]) -> HashMap<String, Vec<String>> {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for p in peripherals {
        for (pin, role) in p.claimed_pins() {
            owners.entry(pin).or_default().push(role);
        }
    }
    owners.retain(|_, list| list.len() > 1);
    owners
}

/// Available GPIO pin options for dropdown cycling on a given architecture.
pub fn gpio_options(is_riscv: bool) -> &'static [&'static str] {
    if is_riscv {
        &[
            "GPIO0", "GPIO1", "GPIO2", "GPIO3", "GPIO4", "GPIO5", "GPIO6", "GPIO7", "GPIO8",
            "GPIO9", "GPIO10", "GPIO20", "GPIO21",
        ]
    } else {
        &[
            "PA0", "PA1", "PA2", "PA3", "PA4", "PA5", "PA6", "PA7", "PA9", "PA10", "PB6", "PB7",
            "PB8", "PB9", "PC13",
        ]
    }
}

/// Bus-aware AF default pin pairs for cycling peripheral bus bindings.
pub fn bus_options(
    kind: PeripheralKind,
    is_riscv: bool,
) -> &'static [(&'static str, &'static str, &'static str)] {
    match (kind, is_riscv) {
        (PeripheralKind::Ssd1306, false) => &[
            ("I2C1", "PB6", "PB7"),
            ("I2C1", "PB8", "PB9"),
            ("I2C2", "PB10", "PB11"),
        ],
        (PeripheralKind::Ssd1306, true) => {
            &[("I2C0", "GPIO5", "GPIO4"), ("I2C0", "GPIO6", "GPIO7")]
        }
        (PeripheralKind::UartConsole, false) => &[
            ("USART1", "PA9", "PA10"),
            ("USART2", "PA2", "PA3"),
            ("USART3", "PB10", "PB11"),
        ],
        (PeripheralKind::UartConsole, true) => {
            &[("UART0", "GPIO21", "GPIO20"), ("UART1", "GPIO4", "GPIO5")]
        }
        (PeripheralKind::SpiLoopback, false) => &[("SPI1", "PA4", "PA5"), ("SPI2", "PB12", "PB13")],
        (PeripheralKind::SpiLoopback, true) => {
            &[("SPI2", "GPIO10", "GPIO6"), ("SPI2", "GPIO7", "GPIO6")]
        }
        _ => &[],
    }
}

/// Cycles a pin binding to the next available pin in `gpio_options`.
pub fn cycle_pin(current: Option<&str>, is_riscv: bool) -> String {
    let opts = gpio_options(is_riscv);
    let next_idx = current
        .and_then(|c| opts.iter().position(|&o| o == c))
        .map_or(0, |i| (i + 1) % opts.len());
    opts[next_idx].to_string()
}

/// Cycles a bus peripheral to its next default `(bus, primary_pin, secondary_pin)` AF tuple.
pub fn cycle_bus(p: &mut PeripheralBinding, is_riscv: bool) {
    let opts = bus_options(p.kind, is_riscv);
    if opts.is_empty() {
        return;
    }
    let idx = opts
        .iter()
        .position(|(b, p1, p2)| {
            p.bus.as_deref() == Some(*b)
                && p.pin.as_deref() == Some(*p1)
                && p.secondary_pin.as_deref() == Some(*p2)
        })
        .map_or(0, |i| (i + 1) % opts.len());
    let (bus, p1, p2) = opts[idx];
    p.bus = Some(bus.to_string());
    p.pin = Some(p1.to_string());
    p.secondary_pin = Some(p2.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_pin_conflicts_accurately() {
        let mut cfg = BoardConfig::default_for("stm32f407", "demo.elf", false);
        assert!(detect_conflicts(&cfg.peripherals).is_empty());

        // Force LED1 onto PA4 (already claimed by SPI1.CS).
        if let Some(led) = cfg
            .peripherals
            .iter_mut()
            .find(|p| p.kind == PeripheralKind::Led)
        {
            led.pin = Some("PA4".to_string());
        }
        let conflicts = detect_conflicts(&cfg.peripherals);
        let owners = conflicts.get("PA4").expect("PA4 conflict expected");
        assert_eq!(owners.len(), 2);
    }

    #[test]
    fn board_config_roundtrips_json() {
        let cfg = BoardConfig::default_for("stm32f407", "demo.elf", false);
        let json = cfg.to_pretty_json().expect("serialize");
        let back: BoardConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(cfg, back);
    }
}
