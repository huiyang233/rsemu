//! ESP32-C3 (RISC-V) on-chip peripheral IP blocks.
//!
//! Reference: ESP32-C3 Technical Reference Manual (TRM).

pub mod clic;
pub mod efuse;
pub mod gpio;
pub mod i2c;
pub mod int_matrix;
pub mod pcr_pmu;
pub mod plic;
pub mod rom;
pub mod spi;
pub mod syscon;
pub mod systimer;
pub mod timg;
pub mod uart;

#[cfg(test)]
mod tests;

pub use clic::{Esp32ClicController, Esp32ClicIntMtxMmio, Esp32ClicMmio, Esp32ClicState};
pub use efuse::Esp32C3Efuse;
pub use gpio::{Esp32C3Gpio, Esp32GpioInputHandle};
pub use i2c::Esp32C3I2c;
pub use int_matrix::{Esp32C3IntController, Esp32C3IntMatrixMmio, Esp32C3IntMatrixState};
pub use pcr_pmu::{Esp32I2cAnaMst, Esp32LpTimer, Esp32LpWdt, Esp32Pcr, Esp32Pmu};
pub use plic::{Esp32IntMtxMmio, Esp32PlicController, Esp32PlicMxMmio, Esp32PlicState};
pub use rom::encode_rom_stub;
pub use spi::Esp32C3Spi;
pub use syscon::{Esp32C3RtcCntl, Esp32C3System};
pub use systimer::Esp32C3Systimer;
pub use timg::Esp32C3Timg;
pub use uart::Esp32C3Uart;

#[inline]
pub(crate) fn merge_write(
    current: u32,
    byte_offset: u64,
    width: rsemu_core::AccessWidth,
    value: u32,
) -> u32 {
    let shift = ((byte_offset & 3) * 8) as u32;
    let mask = width.mask().wrapping_shl(shift);
    (current & !mask) | ((value & width.mask()).wrapping_shl(shift))
}

#[inline]
pub(crate) fn extract_read(word: u32, byte_offset: u64, width: rsemu_core::AccessWidth) -> u32 {
    let shift = ((byte_offset & 3) * 8) as u32;
    (word >> shift) & width.mask()
}
