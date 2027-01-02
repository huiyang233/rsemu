//! ESP32-C3 (RISC-V) on-chip peripheral IP blocks.
//!
//! Reference: ESP32-C3 Technical Reference Manual (TRM).

pub mod clic;
pub mod efuse;
pub mod extmem;
pub mod gpio;
pub mod i2c;
pub mod int_matrix;
pub mod mspi;
pub mod pcr_pmu;
pub mod phy_stub;
pub mod plic;
pub mod rng;
pub mod rom;
pub mod rom_rv32_md5;
pub mod rom_xtensa;
pub mod rom_xtensa_md5;
pub mod saradc;
pub mod sens;
pub mod spi;
pub mod syscon;
pub mod systimer;
pub mod timg;
pub mod uart;
pub mod wifi_mac;
pub mod xtensa_int_matrix;

pub use clic::{Esp32ClicController, Esp32ClicIntMtxMmio, Esp32ClicMmio, Esp32ClicState};
pub use efuse::Esp32C3Efuse;
pub use extmem::{Esp32Extmem, ExtmemVariant};
pub use gpio::{Esp32C3Gpio, Esp32GpioInputHandle, Esp32GpioLayout};
pub use i2c::Esp32C3I2c;
pub use int_matrix::{
    Esp32C3IntController, Esp32C3IntMatrixLayout, Esp32C3IntMatrixMmio, Esp32C3IntMatrixState,
};
pub use mspi::Esp32Mspi;
pub use pcr_pmu::{
    Esp32I2cAnaMst, Esp32LpTimer, Esp32LpWdt, Esp32P4HpSysClkrst, Esp32Pcr, Esp32PcrLayout,
    Esp32Pmu,
};
pub use phy_stub::Esp32PhyStub;
pub use plic::{
    Esp32IntMtxMmio, Esp32IntPri, Esp32PlicController, Esp32PlicMxMmio, Esp32PlicState,
};
pub use rng::Esp32Rng;
pub use rom::encode_rom_stub;
pub use rom_xtensa::{encode_xtensa_j, encode_xtensa_rom_stub};
pub use saradc::Esp32SarAdc;
pub use sens::Esp32Sens;
pub use spi::Esp32C3Spi;
pub use syscon::{Esp32C3RtcCntl, Esp32C3System, Esp32SmpBootState};
pub use systimer::Esp32C3Systimer;
pub use timg::Esp32C3Timg;
pub use uart::Esp32C3Uart;
pub use wifi_mac::{
    DESC_EOF, DESC_LEN_MASK, DESC_LEN_SHIFT, DESC_OWNER, DESC_SIZE_MASK, DMA_DESC_LEN,
    Esp32WifiMac, INT_RX_COMPLETE, INT_TX_COMPLETE, REG_CHANNEL, REG_INT_CLR, REG_INT_ENA,
    REG_INT_STATUS, REG_MAC_ADDR0_HIGH, REG_MAC_ADDR0_LOW, REG_RX_BASE, REG_RX_CTRL, REG_RX_LAST,
    REG_RX_NEXT, REG_TX_DMA_COMPLETE, REG_TX_SLOT0_CONFIG, REG_TX_SLOT0_PLCP0, REG_TX_SLOT0_PLCP1,
    REG_TX_SLOT0_START, RX_CTRL_ENABLE, RX_PKT_CTRL_LEN, TX_START_TRIGGER, encode_rx_ctrl,
};
pub use xtensa_int_matrix::{
    Esp32XtensaIntController, Esp32XtensaIntMatrixMmio, Esp32XtensaIntMatrixState,
    NUM_XTENSA_CPU_INTS, NUM_XTENSA_SOURCES, UNMAPPED_CPU_LINE, XTENSA_CPU_INT_LEVELS,
    xtensa_cpu_int_level,
};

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
