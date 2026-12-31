//! ESP32-C3 eFuse Controller (`0x6000_8800`, size `0x800`) read-only stub.
//!
//! Reference: ESP32-C3 TRM Chapter 4 (eFuse Controller).

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::extract_read;

/// Minimal read-only eFuse block supplying sane defaults (chip revision, 40 MHz XTAL).
pub struct Esp32C3Efuse {
    name: String,
}

impl Esp32C3Efuse {
    /// Creates a new ESP32-C3 eFuse register block.
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

impl MmioPeripheral for Esp32C3Efuse {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            // RD_MAC_SPI_SYS_3: wafer version / package hints (ESP32-C3 rev 0.3)
            0x050 => 3 << 18,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, _offset: u64, _width: AccessWidth, _value: u32, _ctx: &mut SimContext<'_>) {
        // eFuse programming is ignored in this initial model.
    }
}
