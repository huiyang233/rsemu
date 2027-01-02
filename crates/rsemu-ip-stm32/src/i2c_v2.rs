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
    txdr_preload: Option<u8>,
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
            txdr_preload: None,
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
                if let Some(pre) = self.txdr_preload.take() {
                    if let Some(slave) = self.slave.as_mut() {
                        slave.write_byte(pre);
                    }
                    self.busy_until_ps = ctx.now_ps().saturating_add(self.byte_time_ps(ctx));
                    self.remaining_bytes -= 1;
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
                } else {
                    self.isr |= ISR_TXIS | ISR_TXE;
                }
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
                    self.txdr_preload = None;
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
                if self.remaining_bytes == 0 {
                    // HAL_I2C_Master_Transmit preloads the first byte into TXDR before setting CR2.START=1.
                    self.txdr_preload = Some(byte);
                    self.isr &= !(ISR_TXIS | ISR_TXE);
                    return;
                }
                if let Some(slave) = self.slave.as_mut() {
                    slave.write_byte(byte);
                }
                self.busy_until_ps = ctx.now_ps().saturating_add(self.byte_time_ps(ctx));
                self.remaining_bytes -= 1;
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
        self.txdr_preload = None;
        self.busy_until_ps = 0;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[derive(Default)]
    struct LogSlave {
        events: Vec<(bool, u8)>,
        stopped: u32,
    }

    impl I2cSlave for LogSlave {
        fn address(&mut self, addr7: u8, read: bool) -> bool {
            assert!(!read);
            assert_eq!(addr7, 0x3C);
            self.events.push((true, addr7));
            true
        }

        fn write_byte(&mut self, byte: u8) {
            self.events.push((false, byte));
        }

        fn read_byte(&mut self) -> u8 {
            0xFF
        }

        fn stop(&mut self) {
            self.stopped += 1;
        }

        fn reset(&mut self) {
            self.events.clear();
            self.stopped = 0;
        }
    }

    #[test]
    fn i2c_v2_buffers_pre_start_txdr_preload_and_completes_autoend() {
        use std::sync::{Arc, Mutex};
        struct SharedSlave(Arc<Mutex<LogSlave>>);
        impl I2cSlave for SharedSlave {
            fn address(&mut self, addr7: u8, read: bool) -> bool {
                self.0.lock().unwrap().address(addr7, read)
            }
            fn write_byte(&mut self, byte: u8) {
                self.0.lock().unwrap().write_byte(byte);
            }
            fn read_byte(&mut self) -> u8 {
                self.0.lock().unwrap().read_byte()
            }
            fn stop(&mut self) {
                self.0.lock().unwrap().stop();
            }
            fn reset(&mut self) {
                self.0.lock().unwrap().reset();
            }
        }

        let log = Arc::new(Mutex::new(LogSlave::default()));
        let mut i2c = Stm32I2cV2::new(
            "I2C1",
            "pclk1",
            None,
            Some(Box::new(SharedSlave(log.clone()))),
        );
        let mut clocks = ClockTree::new();
        clocks.set_hz("pclk1", 170_000_000);
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );

        let payload = [0x00u8, 0xAE, 0x20, 0x00, 0x8D, 0x14, 0xAF];
        // Preload first byte into TXDR BEFORE setting CR2.START=1 (matches STM32CubeG4 HAL).
        i2c.write(0x28, AccessWidth::Byte, u32::from(payload[0]), &mut ctx);
        assert!(log.lock().unwrap().events.is_empty());

        let cr2 = (0x3Cu32 << 1) | ((payload.len() as u32) << 16) | CR2_AUTOEND | CR2_START;
        i2c.write(0x04, AccessWidth::Word, cr2, &mut ctx);
        assert_eq!(
            log.lock().unwrap().events,
            vec![(true, 0x3C), (false, 0x00)]
        );
        // Advance virtual time past the first byte shift time so TXIS becomes visible.
        let mut ctx_later = SimContext::new(
            100_000_000,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_ne!(
            i2c.read(0x18, AccessWidth::Word, &mut ctx_later) & ISR_TXIS,
            0
        );

        for &b in &payload[1..] {
            i2c.write(0x28, AccessWidth::Byte, u32::from(b), &mut ctx_later);
        }
        assert_ne!(
            i2c.read(0x18, AccessWidth::Word, &mut ctx_later) & ISR_STOPF,
            0
        );
        let guard = log.lock().unwrap();
        assert_eq!(guard.stopped, 1);
        let sent: Vec<u8> = guard.events.iter().filter(|e| !e.0).map(|e| e.1).collect();
        assert_eq!(sent, payload);
    }
}
