//! JSON schema types for declarative SoC descriptions.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Top-level CPU architecture selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocArchConfig {
    ArmM,
    Riscv32,
    Xtensa,
}

/// Top-level interrupt controller selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntcConfig {
    ArmNvic,
    Esp32c2IntMatrix,
    Esp32c3IntMatrix,
    Esp32Plic,
    Esp32Clic,
    Esp32XtensaIntMatrix,
}

/// Optional Mask ROM trampoline stub loaded into an executable ROM region.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RomStubConfig {
    pub addr: String,
    pub kind: String,
}

/// Optional initial 32-bit word written into RAM/ROM during SoC assembly
/// (e.g., ESP32 Mask ROM DRAM variables such as `rom_spiflash_legacy_data`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitialWordConfig {
    pub addr: String,
    pub value: String,
}

/// Contiguous RAM or ROM/Flash segment declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRegionEntryConfig {
    pub name: String,
    pub start: String,
    pub size: String,
    #[serde(default)]
    pub writable: bool,
    #[serde(default)]
    pub executable: bool,
}

/// Memory alias window declaration (e.g., boot flash alias at `0x0000_0000`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AliasConfig {
    pub alias_start: String,
    pub size: String,
    pub target_start: String,
}

/// Peripheral bit-band alias declaration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BitBandConfig {
    pub alias_start: String,
    pub alias_end: String,
    pub target_base: String,
}

/// Fallback MMIO range backed by SVD reset defaults when no IP owns an address.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FallbackRangeConfig {
    pub start: String,
    pub end: String,
}

/// Single on-chip IP block instance inside an SoC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocPeripheralConfig {
    pub name: String,
    /// Versioned IP identifier (e.g., `"stm32.usart.v2"`, `"esp32c3.uart"`).
    pub ip: String,
    pub base: String,
    pub size: String,
    #[serde(default)]
    pub irq: Option<u32>,
    #[serde(default)]
    pub irqs: Vec<Option<u32>>,
    #[serde(default)]
    pub clock_domain: Option<String>,
    #[serde(default)]
    pub params: HashMap<String, String>,
}

/// Complete declarative SoC manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocConfig {
    pub id: String,
    pub name: String,
    pub arch: SocArchConfig,
    pub cpu_profile: String,
    pub intc: IntcConfig,
    #[serde(default)]
    pub intc_base: Option<String>,
    #[serde(default)]
    pub intc_ctrl_base: Option<String>,
    #[serde(default)]
    pub intc_core1_base: Option<String>,
    #[serde(default = "default_cores")]
    pub cores: usize,
    #[serde(default)]
    pub core1_entry_addr: Option<String>,
    pub entry_addr: String,
    #[serde(default)]
    pub initial_sp: Option<String>,
    #[serde(default = "default_cpu_domain")]
    pub cpu_clock_domain: String,
    #[serde(default)]
    pub default_clocks: HashMap<String, u64>,
    #[serde(default)]
    pub memory_regions: Vec<MemoryRegionEntryConfig>,
    #[serde(default)]
    pub aliases: Vec<AliasConfig>,
    #[serde(default)]
    pub bitbands: Vec<BitBandConfig>,
    #[serde(default)]
    pub fallback_ranges: Vec<FallbackRangeConfig>,
    #[serde(default)]
    pub rom_stubs: Vec<RomStubConfig>,
    #[serde(default)]
    pub initial_words: Vec<InitialWordConfig>,
    #[serde(default)]
    pub svd_file: Option<String>,
    #[serde(default)]
    pub peripherals: Vec<SocPeripheralConfig>,
}

fn default_cpu_domain() -> String {
    "cpu".to_string()
}

fn default_cores() -> usize {
    1
}

/// Parses a decimal or `0x`-prefixed hexadecimal `u64` string.
pub fn parse_u64_addr(raw: &str) -> Result<u64, String> {
    let s = raw.trim().replace('_', "");
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|e| format!("invalid hex address '{raw}': {e}"))
    } else {
        s.parse::<u64>()
            .map_err(|e| format!("invalid address '{raw}': {e}"))
    }
}
