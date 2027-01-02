//! ESP32 hardware RNG peripheral stub (`0x6002_6000` on ESP32-C3, `0x6003_5000` on ESP32-S3,
//! `0x600B_2800` on ESP32-C6 / ESP32-H2).
//!
//! Reference: ESP32-C3 TRM Chapter 24 (Random Number Generator); ESP32-C6/H2 `LP_PERI.RNG_DATA`
//! (`esp32c6` / `esp32h2` SVD/PAC).
//! Default `DATA` register offset:
//! - ESP32-C3: `0x0B0`
//! - ESP32-C6: `0x008` (`LP_PERI.RNG_DATA` at `0x600B_2808`)
//! - ESP32-H2: `0x008` (`RNG.DATA` at `0x600B_2808`, rev <= 1.02)
//! - ESP32-S3: `0x110`
//! - ESP32:    `0x144`
//!
//! Uses a deterministic `xorshift64*` PRNG so firmware polling `RNG_DATA_REG` receives fresh,
//! non-zero 32-bit entropy values on every read while keeping CI runs reproducible.

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::extract_read;

const DEFAULT_NONZERO_SEED: u64 = 0x9E37_79B9_7F4A_7C15;
const XORSHIFT64_STAR_MULT: u64 = 0x2545_F491_4F6C_DD1D;

/// Deterministic ESP32 hardware RNG peripheral.
pub struct Esp32Rng {
    name: String,
    data_offset: u64,
    initial_seed: u64,
    state: u64,
}

impl Esp32Rng {
    /// Creates a new ESP32 RNG peripheral with configurable `DATA` register offset and PRNG seed.
    ///
    /// If `seed` is `0`, a fixed non-zero seed is substituted so the generator never stalls at zero.
    pub fn new(name: impl Into<String>, data_offset: u64, seed: u64) -> Self {
        let initial_seed = if seed == 0 {
            DEFAULT_NONZERO_SEED
        } else {
            seed
        };
        Self {
            name: name.into(),
            data_offset: data_offset & !3,
            initial_seed,
            state: initial_seed,
        }
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        let out = x.wrapping_mul(XORSHIFT64_STAR_MULT);
        let word = (out >> 32) as u32;
        if word == 0 { (out as u32).max(1) } else { word }
    }
}

impl MmioPeripheral for Esp32Rng {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        if reg == self.data_offset {
            extract_read(self.next_u32(), offset, width)
        } else {
            0
        }
    }

    fn write(&mut self, _offset: u64, _width: AccessWidth, _value: u32, _ctx: &mut SimContext<'_>) {
        // RNG DATA register is read-only.
    }

    fn reset(&mut self) {
        self.state = self.initial_seed;
    }
}
