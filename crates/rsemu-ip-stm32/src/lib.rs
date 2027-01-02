//! Reusable STM32 on-chip IP blocks organized by hardware IP version (v1 / v2 / v3).
//!
//! Each module implements `rsemu_core::MmioPeripheral` (and `InterruptController` where
//! applicable) with virtual-time precision, lazy polling timestamps, and strict RW/RO/W1C/W0C
//! register semantics.

pub mod adc;
pub mod dbgmcu;
pub mod dma;
pub mod exti;
pub mod gpio_v1;
pub mod gpio_v2;
pub mod i2c_v1;
pub mod i2c_v2;
pub mod nvic;
pub mod otg_fs;
pub mod pwr_flash;
pub mod rcc;
pub mod rtc;
pub mod spi_v1;
pub mod spi_v2;
pub mod tim;
pub mod usart_v1;
pub mod usart_v2;

pub use adc::{AdcInputHandle, AdcVariant, Stm32Adc};
pub use dbgmcu::Stm32Dbgmcu;
pub use dma::{Stm32DmaV1, Stm32DmaV2};
pub use exti::{ExtiHandle, Stm32Exti};
pub use gpio_v1::Stm32GpioV1;
pub use gpio_v2::Stm32GpioV2;
pub use i2c_v1::Stm32I2cV1;
pub use i2c_v2::Stm32I2cV2;
pub use nvic::{
    ArmNvicController, ArmNvicState, DwtMmio, FpuMmio, NvicMmio, ScbMmio, StirMmio, SysTickMmio,
};
pub use otg_fs::Stm32OtgFs;
pub use pwr_flash::{Stm32Flash, Stm32Pwr};
pub use rcc::{RccVariant, Stm32Rcc};
pub use rtc::Stm32Rtc;
pub use spi_v1::Stm32SpiV1;
pub use spi_v2::Stm32SpiV2;
pub use tim::Stm32Timer;
pub use usart_v1::Stm32UsartV1;
pub use usart_v2::Stm32UsartV2;

/// Shared external input injection handle for GPIO ports.
#[derive(Debug, Clone)]
pub struct GpioInputHandle {
    input_mask: std::sync::Arc<std::sync::Mutex<u16>>,
    driven_mask: std::sync::Arc<std::sync::Mutex<u16>>,
}

impl GpioInputHandle {
    pub(crate) fn new(
        input_mask: std::sync::Arc<std::sync::Mutex<u16>>,
        driven_mask: std::sync::Arc<std::sync::Mutex<u16>>,
    ) -> Self {
        Self {
            input_mask,
            driven_mask,
        }
    }

    /// Drives a single input pin high or low on the associated GPIO port.
    pub fn set_pin(&self, pin: u8, high: bool) {
        if pin >= 16 {
            return;
        }
        if let Ok(mut driven) = self.driven_mask.lock() {
            *driven |= 1u16 << pin;
        }
        if let Ok(mut mask) = self.input_mask.lock() {
            if high {
                *mask |= 1u16 << pin;
            } else {
                *mask &= !(1u16 << pin);
            }
        }
    }

    /// Reads the current external input pin mask.
    pub fn get_mask(&self) -> u16 {
        self.input_mask.lock().map(|m| *m).unwrap_or(0)
    }
}

/// Helper to merge a partial MMIO write (8/16/32-bit) into a 32-bit register word.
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

/// Helper to extract a partial MMIO read (8/16/32-bit) from a 32-bit register word.
#[inline]
pub(crate) fn extract_read(word: u32, byte_offset: u64, width: rsemu_core::AccessWidth) -> u32 {
    let shift = ((byte_offset & 3) * 8) as u32;
    (word >> shift) & width.mask()
}
