//! STM32 I2C v2 IP block (STM32F0/F3/F7/G0/G4/L0/L4/H7).
//!
//! Reference: STM32G4xx RM0440 Section 36.7.
//! Register map: `0x00` CR1, `0x04` CR2, `0x08` OAR1, `0x10` TIMINGR, `0x18` ISR,
//! `0x1C` ICR (W1C), `0x24` RXDR, `0x28` TXDR.

use rsemu_core::{AccessWidth, I2cSlave, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps};

use crate::{extract_read, merge_write};

const CR2_RD_WRN: u32 = 1 << 10;
const CR2_START: u32 = 1 << 13;
const CR2_STOP: u32 = 1 << 14;
const CR2_AUTOEND: u32 = 1 << 25;

const ISR_TXE: u32 = 1 << 0;
const ISR_TXIS: u32 = 1 << 1;
const ISR_RXNE: u32 = 1 << 2;
const ISR_NACKF: u32 = 1 << 4;
const ISR_STOPF: u32 = 1 << 5;
const ISR_TC: u32 = 1 << 6;

/// STM32 I2C v2 master-mode peripheral connected to an `I2cSlave`.
pub struct Stm32I2cV2 {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    slave: Option<Box<dyn I2cSlave>>,
    cr1: u32,
    cr2: u32,
    oar1: u32,
    timingr: u32,
    isr: u32,
    remaining_bytes: u32,
    is_read: bool,
    busy_until_ps: SimTimePs,
}

impl Stm32I2cV2 {
    /// Creates a new I2C v2 peripheral instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq: Option<u32>,
        slave: Option<Box<dyn I2cSlave>>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq,
            slave,
            cr1: 0,
            cr2: 0,
            oar1: 0,
            timingr: 0,
            isr: ISR_TXE,
            remaining_bytes: 0,
            is_read: false,
            busy_until_ps: 0,
        }
    }

    fn byte_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let pclk = ctx.clock_hz(&self.clock_domain).max(1);
        let presc = u64::from(((self.timingr >> 28) & 0xF) + 1);
        let scll = u64::from((self.timingr & 0xFF) + 1);
        let sclh = u64::from(((self.timingr >> 8) & 0xFF) + 1);
        let scl_hz = (pclk / (presc * (scll + sclh)).max(1)).max(1);
        cycles_to_ps(9, scl_hz).max(1)
    }

    fn start_transfer(&mut self, ctx: &mut SimContext<'_>) {
        let addr7 = ((self.cr2 >> 1) & 0x7F) as u8;
        let is_read = (self.cr2 & CR2_RD_WRN) != 0;
        let nbytes = (self.cr2 >> 16) & 0xFF;
        self.is_read = is_read;
        self.remaining_bytes = nbytes;

        let ack = self
            .slave
            .as_mut()
            .is_some_and(|s| s.address(addr7, is_read));
        self.isr &= !(ISR_TC | ISR_NACKF | ISR_STOPF);
        if ack {
            if is_read {
                if nbytes > 0 {
                    self.isr |= ISR_RXNE;
                } else {
                    self.isr |= ISR_TC;
                }
            } else if nbytes > 0 {
                self.isr |= ISR_TXIS | ISR_TXE;
            } else {
                self.isr |= ISR_TC;
            }
        } else {
            self.isr |= ISR_NACKF | ISR_STOPF;
            self.remaining_bytes = 0;
        }
        if let Some(irq) = self.irq
            && (self.cr1 & 0x7E) != 0
        {
            ctx.raise_irq(irq);
        }
    }
}

impl MmioPeripheral for Stm32I2cV2 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.cr1,
            0x04 => self.cr2,
            0x08 => self.oar1,
            0x10 => self.timingr,
            0x18 => {
                let mut isr = self.isr;
                if ctx.now_ps() < self.busy_until_ps {
                    isr &= !ISR_TXIS;
                }
                isr
            }
            0x24 => {
                let b = if self.is_read && self.remaining_bytes > 0 {
                    self.remaining_bytes -= 1;
                    let val = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                    if self.remaining_bytes == 0 {
                        self.isr &= !ISR_RXNE;
                        if (self.cr2 & CR2_AUTOEND) != 0 {
                            if let Some(slave) = self.slave.as_mut() {
                                slave.stop();
                            }
                            self.isr |= ISR_STOPF;
                        } else {
                            self.isr |= ISR_TC;
                        }
                    }
                    val
                } else {
                    0
                };
                u32::from(b)
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => self.cr1 = merge_write(self.cr1, offset, width, value),
            0x04 => {
                let next = merge_write(self.cr2, offset, width, value);
                self.cr2 = next & !(CR2_START | CR2_STOP);
                if (next & CR2_START) != 0 {
                    self.start_transfer(ctx);
                }
                if (next & CR2_STOP) != 0 {
                    if let Some(slave) = self.slave.as_mut() {
                        slave.stop();
                    }
                    self.isr |= ISR_STOPF;
                    self.isr &= !(ISR_TXIS | ISR_RXNE | ISR_TC);
                    self.remaining_bytes = 0;
                }
            }
            0x08 => self.oar1 = merge_write(self.oar1, offset, width, value),
            0x10 => self.timingr = merge_write(self.timingr, offset, width, value),
            0x1C => {
                // ICR (W1C)
                let clr = merge_write(0, offset, width, value);
                self.isr &= !clr;
            }
            0x28 => {
                let byte = (value & 0xFF) as u8;
                if let Some(slave) = self.slave.as_mut() {
                    slave.write_byte(byte);
                }
                self.busy_until_ps = ctx.now_ps().saturating_add(self.byte_time_ps(ctx));
                if self.remaining_bytes > 0 {
                    self.remaining_bytes -= 1;
                }
                if self.remaining_bytes == 0 {
                    self.isr &= !ISR_TXIS;
                    if (self.cr2 & CR2_AUTOEND) != 0 {
                        if let Some(slave) = self.slave.as_mut() {
                            slave.stop();
                        }
                        self.isr |= ISR_STOPF;
                    } else {
                        self.isr |= ISR_TC;
                    }
                } else {
                    self.isr |= ISR_TXIS | ISR_TXE;
                }
            }
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.cr1 = 0;
        self.cr2 = 0;
        self.oar1 = 0;
        self.timingr = 0;
        self.isr = ISR_TXE;
        self.remaining_bytes = 0;
        self.is_read = false;
        self.busy_until_ps = 0;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
