//! STM32 I2C v1 IP block (STM32F1/F2/F4).
//!
//! Reference: RM0008 Section 26.6, RM0090 Section 27.6.
//! Register map: `0x00` CR1, `0x04` CR2, `0x08` OAR1, `0x0C` OAR2, `0x10` DR,
//! `0x14` SR1, `0x18` SR2, `0x1C` CCR, `0x20` TRISE.

use rsemu_core::{AccessWidth, I2cSlave, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps};

use crate::{extract_read, merge_write};

const CR1_START: u32 = 1 << 8;
const CR1_STOP: u32 = 1 << 9;
const CR1_ACK: u32 = 1 << 10;
const SR1_SB: u32 = 1 << 0;
const SR1_ADDR: u32 = 1 << 1;
const SR1_BTF: u32 = 1 << 2;
const SR1_RXNE: u32 = 1 << 6;
const SR1_TXE: u32 = 1 << 7;
const SR1_AF: u32 = 1 << 10;
const SR2_MSL: u32 = 1 << 0;
const SR2_BUSY: u32 = 1 << 1;
const SR2_TRA: u32 = 1 << 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum I2cV1Phase {
    Idle,
    StartSent,
    MasterWrite,
    MasterRead,
}

/// STM32 I2C v1 master-mode peripheral connected to an `I2cSlave`.
pub struct Stm32I2cV1 {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    slave: Option<Box<dyn I2cSlave>>,
    cr1: u32,
    cr2: u32,
    oar1: u32,
    oar2: u32,
    ccr: u32,
    trise: u32,
    sr1: u32,
    sr2: u32,
    phase: I2cV1Phase,
    busy_until_ps: SimTimePs,
    rx_ready_ps: SimTimePs,
    rx_pending: bool,
    stop_pending: bool,
    last_rx: u8,
}

impl Stm32I2cV1 {
    /// Creates a new I2C v1 peripheral instance.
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
            oar2: 0,
            ccr: 0,
            trise: 2,
            sr1: 0,
            sr2: 0,
            phase: I2cV1Phase::Idle,
            busy_until_ps: 0,
            rx_ready_ps: 0,
            rx_pending: false,
            stop_pending: false,
            last_rx: 0,
        }
    }

    fn finish_stop(&mut self) {
        if self.phase != I2cV1Phase::Idle
            && let Some(slave) = self.slave.as_mut()
        {
            slave.stop();
        }
        self.phase = I2cV1Phase::Idle;
        self.rx_pending = false;
        self.stop_pending = false;
        self.sr1 &= !(SR1_SB | SR1_ADDR | SR1_TXE | SR1_BTF | SR1_RXNE);
        self.sr2 &= !(SR2_MSL | SR2_BUSY | SR2_TRA);
    }

    fn update_rx_flags(&mut self, now_ps: SimTimePs) {
        if self.phase == I2cV1Phase::MasterRead && self.rx_pending && now_ps >= self.rx_ready_ps {
            self.rx_pending = false;
            self.sr1 |= SR1_RXNE;
            if (self.cr1 & CR1_ACK) != 0 {
                self.sr1 |= SR1_BTF;
            }
        }
    }

    fn byte_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let pclk = ctx.clock_hz(&self.clock_domain).max(1);
        let ccr = u64::from((self.ccr & 0x0FFF).max(1));
        let fs = (self.ccr & (1 << 15)) != 0;
        let scl_hz = if fs {
            (pclk / (ccr * 3)).max(1)
        } else {
            (pclk / (ccr * 2)).max(1)
        };
        // 8 data bits + 1 ACK bit = 9 SCL cycles per byte.
        cycles_to_ps(9, scl_hz).max(1)
    }
}

impl MmioPeripheral for Stm32I2cV1 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.cr1,
            0x04 => self.cr2,
            0x08 => self.oar1,
            0x0C => self.oar2,
            0x10 => {
                if self.phase == I2cV1Phase::MasterRead {
                    let b = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                    self.last_rx = b;
                    self.sr1 &= !(SR1_RXNE | SR1_BTF);
                    if self.stop_pending {
                        self.finish_stop();
                    } else if (self.cr1 & CR1_ACK) != 0 {
                        // Schedule next byte lazily while master continues ACKing reads.
                        self.rx_pending = true;
                        self.rx_ready_ps = ctx.now_ps().saturating_add(self.byte_time_ps(ctx));
                    } else {
                        self.rx_pending = false;
                    }
                    u32::from(b)
                } else {
                    u32::from(self.last_rx)
                }
            }
            0x14 => {
                self.update_rx_flags(ctx.now_ps());
                let mut sr1 = self.sr1;
                if ctx.now_ps() < self.busy_until_ps {
                    sr1 &= !(SR1_TXE | SR1_BTF);
                }
                sr1
            }
            0x18 => {
                // Reading SR2 after SR1 clears ADDR flag per RM0090.
                self.sr1 &= !SR1_ADDR;
                self.sr2
            }
            0x1C => self.ccr,
            0x20 => self.trise,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                let next = merge_write(self.cr1, offset, width, value);
                self.cr1 = next & !(CR1_START | CR1_STOP);
                if (next & CR1_START) != 0 {
                    self.phase = I2cV1Phase::StartSent;
                    self.sr1 |= SR1_SB;
                    self.sr2 |= SR2_MSL | SR2_BUSY;
                    if let Some(irq) = self.irq
                        && (self.cr2 & (1 << 9)) != 0
                    {
                        ctx.raise_irq(irq);
                    }
                }
                if (next & CR1_STOP) != 0 {
                    // Per RM0090 1-byte / last-byte read sequence, firmware clears ACK and sets STOP
                    // before reading the final byte from DR; defer STOP until DR is drained.
                    if self.phase == I2cV1Phase::MasterRead
                        && (self.cr1 & CR1_ACK) == 0
                        && ((self.sr1 & SR1_RXNE) != 0 || self.rx_pending)
                    {
                        self.stop_pending = true;
                    } else {
                        self.finish_stop();
                    }
                }
            }
            0x04 => self.cr2 = merge_write(self.cr2, offset, width, value),
            0x08 => self.oar1 = merge_write(self.oar1, offset, width, value),
            0x0C => self.oar2 = merge_write(self.oar2, offset, width, value),
            0x10 => {
                let byte = (value & 0xFF) as u8;
                match self.phase {
                    I2cV1Phase::StartSent => {
                        let addr7 = byte >> 1;
                        let is_read = (byte & 1) != 0;
                        let ack = self
                            .slave
                            .as_mut()
                            .is_some_and(|s| s.address(addr7, is_read));
                        self.sr1 &= !SR1_SB;
                        if ack {
                            self.sr1 |= SR1_ADDR;
                            if is_read {
                                self.phase = I2cV1Phase::MasterRead;
                                self.sr2 &= !SR2_TRA;
                                self.sr1 |= SR1_RXNE;
                                self.rx_pending = false;
                                self.stop_pending = false;
                                if (self.cr1 & CR1_ACK) != 0 {
                                    self.sr1 |= SR1_BTF;
                                }
                            } else {
                                self.phase = I2cV1Phase::MasterWrite;
                                self.sr2 |= SR2_TRA;
                                self.sr1 |= SR1_TXE;
                            }
                        } else {
                            self.sr1 |= SR1_AF;
                            self.phase = I2cV1Phase::Idle;
                        }
                    }
                    I2cV1Phase::MasterWrite => {
                        if let Some(slave) = self.slave.as_mut() {
                            slave.write_byte(byte);
                        }
                        self.busy_until_ps = ctx.now_ps().saturating_add(self.byte_time_ps(ctx));
                        self.sr1 |= SR1_TXE | SR1_BTF;
                    }
                    _ => {}
                }
            }
            0x14 => {
                // AF bit is W0C.
                let w = merge_write(0xFFFF_FFFF, offset, width, value);
                if (w & SR1_AF) == 0 {
                    self.sr1 &= !SR1_AF;
                }
            }
            0x1C => self.ccr = merge_write(self.ccr, offset, width, value),
            0x20 => self.trise = merge_write(self.trise, offset, width, value),
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.cr1 = 0;
        self.cr2 = 0;
        self.oar1 = 0;
        self.oar2 = 0;
        self.ccr = 0;
        self.trise = 2;
        self.sr1 = 0;
        self.sr2 = 0;
        self.phase = I2cV1Phase::Idle;
        self.busy_until_ps = 0;
        self.rx_ready_ps = 0;
        self.rx_pending = false;
        self.stop_pending = false;
        self.last_rx = 0;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
