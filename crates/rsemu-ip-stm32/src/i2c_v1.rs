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
const CR1_POS: u32 = 1 << 11;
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
    rx_dr: Option<u8>,
    rx_shift_full: bool,
    rx_in_flight: bool,
    stop_pending: bool,
    method2_tail: bool,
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
            rx_dr: None,
            rx_shift_full: false,
            rx_in_flight: false,
            stop_pending: false,
            method2_tail: false,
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
        self.rx_dr = None;
        self.rx_shift_full = false;
        self.rx_in_flight = false;
        self.stop_pending = false;
        self.method2_tail = false;
        self.sr1 &= !(SR1_SB | SR1_ADDR | SR1_TXE | SR1_BTF | SR1_RXNE);
        self.sr2 &= !(SR2_MSL | SR2_BUSY | SR2_TRA);
    }

    fn update_rx_flags(&mut self, now_ps: SimTimePs, byte_time_ps: SimTimePs) {
        if self.phase != I2cV1Phase::MasterRead {
            return;
        }
        // Advance at most two pipeline stages (DR + shift register).
        // Defer slave.read_byte() until a byte enters DR so speculative shift-register
        // prefetch never consumes an unread byte from a slave before STOP.
        for _ in 0..2 {
            if !self.rx_in_flight || now_ps < self.rx_ready_ps {
                break;
            }
            let ready_at = self.rx_ready_ps;
            self.rx_in_flight = false;
            if self.rx_dr.is_none() {
                let b = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                self.rx_dr = Some(b);
                if (self.cr1 & CR1_ACK) != 0 && !self.stop_pending && !self.rx_shift_full {
                    self.rx_in_flight = true;
                    self.rx_ready_ps = ready_at.saturating_add(byte_time_ps);
                }
            } else if !self.rx_shift_full {
                self.rx_shift_full = true;
            }
        }
        if self.rx_dr.is_some() {
            self.sr1 |= SR1_RXNE;
        } else {
            self.sr1 &= !SR1_RXNE;
        }
        if self.rx_dr.is_some() && self.rx_shift_full {
            self.sr1 |= SR1_BTF;
        } else {
            self.sr1 &= !SR1_BTF;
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
                    let byte_time = self.byte_time_ps(ctx);
                    self.update_rx_flags(ctx.now_ps(), byte_time);
                    let had_btf = (self.sr1 & SR1_BTF) != 0;
                    let b = self
                        .rx_dr
                        .take()
                        .or_else(|| self.slave.as_mut().map(|s| s.read_byte()))
                        .unwrap_or(0xFF);
                    self.last_rx = b;
                    if self.rx_shift_full {
                        self.rx_shift_full = false;
                        let next_b = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                        self.rx_dr = Some(next_b);
                    }
                    if self.rx_dr.is_some() {
                        self.sr1 |= SR1_RXNE;
                    } else {
                        self.sr1 &= !SR1_RXNE;
                    }
                    self.sr1 &= !SR1_BTF;
                    if self.stop_pending {
                        if self.rx_dr.is_none() && !self.rx_shift_full && !self.rx_in_flight {
                            self.finish_stop();
                        }
                    } else if (self.cr1 & CR1_ACK) != 0 || had_btf {
                        if had_btf && (self.cr1 & CR1_ACK) == 0 {
                            // RM0008 §26.3.3 Method 2 tail: ACK cleared with BTF=1 before reading
                            // byte N-2; clock final byte N before STOP completes.
                            self.method2_tail = true;
                        }
                        if !self.rx_in_flight && (self.rx_dr.is_none() || !self.rx_shift_full) {
                            self.rx_in_flight = true;
                            self.rx_ready_ps = ctx.now_ps().saturating_add(byte_time);
                        }
                    }
                    u32::from(b)
                } else {
                    u32::from(self.last_rx)
                }
            }
            0x14 => {
                let byte_time = self.byte_time_ps(ctx);
                self.update_rx_flags(ctx.now_ps(), byte_time);
                let mut sr1 = self.sr1;
                if ctx.now_ps() < self.busy_until_ps {
                    sr1 &= !(SR1_TXE | SR1_BTF);
                }
                sr1
            }
            0x18 => {
                // Reading SR2 after SR1 clears ADDR flag per RM0090.
                let was_addr = (self.sr1 & SR1_ADDR) != 0;
                self.sr1 &= !SR1_ADDR;
                if was_addr
                    && self.phase == I2cV1Phase::MasterRead
                    && !self.rx_in_flight
                    && !self.rx_shift_full
                    && !self.stop_pending
                    && (self.cr1 & (CR1_ACK | CR1_POS)) != 0
                {
                    self.rx_in_flight = true;
                    self.rx_ready_ps = ctx.now_ps().saturating_add(self.byte_time_ps(ctx));
                }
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
                    if self.phase == I2cV1Phase::MasterRead && (self.cr1 & CR1_ACK) == 0 {
                        let byte_time = self.byte_time_ps(ctx);
                        self.update_rx_flags(ctx.now_ps(), byte_time);
                        if self.rx_dr.is_some() {
                            if !self.method2_tail && (self.cr1 & CR1_POS) == 0 {
                                // Simple polling / 1-byte read: firmware cleared ACK and set STOP
                                // expecting to drain only the byte already in DR, then finish STOP.
                                self.rx_shift_full = false;
                                self.rx_in_flight = false;
                            }
                            self.stop_pending = true;
                        } else if self.rx_shift_full || self.rx_in_flight {
                            self.stop_pending = true;
                        } else {
                            self.finish_stop();
                        }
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
                                let b0 = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                                self.rx_dr = Some(b0);
                                self.rx_shift_full = false;
                                self.rx_in_flight = false;
                                self.stop_pending = false;
                                self.method2_tail = false;
                                self.sr1 |= SR1_RXNE;
                                self.sr1 &= !SR1_BTF;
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
        self.rx_dr = None;
        self.rx_shift_full = false;
        self.rx_in_flight = false;
        self.stop_pending = false;
        self.method2_tail = false;
        self.last_rx = 0;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId, ms_to_ps};

    use super::*;

    struct SeqI2c {
        data: VecDeque<u8>,
        stops: Arc<Mutex<u32>>,
    }

    impl I2cSlave for SeqI2c {
        fn address(&mut self, addr7: u8, _read: bool) -> bool {
            addr7 == 0x50
        }
        fn write_byte(&mut self, _data: u8) {}
        fn read_byte(&mut self) -> u8 {
            self.data.pop_front().unwrap_or(0xFF)
        }
        fn stop(&mut self) {
            *self.stops.lock().unwrap() += 1;
        }
        fn reset(&mut self) {}
    }

    fn make_i2c(data: Vec<u8>) -> (Stm32I2cV1, Arc<Mutex<u32>>) {
        let stops = Arc::new(Mutex::new(0u32));
        let i2c = Stm32I2cV1::new(
            "I2C1",
            "pclk1",
            None,
            Some(Box::new(SeqI2c {
                data: VecDeque::from(data),
                stops: stops.clone(),
            })),
        );
        (i2c, stops)
    }

    fn wait_sr1_flag(
        i2c: &mut Stm32I2cV1,
        flag: u32,
        t: &mut SimTimePs,
        clocks: &mut ClockTree,
        sched: &mut EventScheduler,
        intc: &mut NullInterruptController,
        stop: &mut bool,
    ) {
        for _ in 0..20 {
            let mut ctx = SimContext::new(*t, clocks, sched, intc, PeriphId(0), stop, None);
            if (i2c.read(0x14, AccessWidth::Word, &mut ctx) & flag) != 0 {
                return;
            }
            *t += ms_to_ps(1) / 10; // 100us step (> 1 byte at 100kHz)
        }
        panic!("timed out waiting for SR1 flag {flag:#x}");
    }

    #[test]
    fn i2c_v1_method2_one_two_three_four_byte_reads() {
        let mut clocks = ClockTree::new();
        clocks.set_hz("pclk1", 16_000_000);
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;

        // 1-byte read (stm32f1xx-hal sequence: ACK cleared before SR2 clears ADDR).
        {
            let (mut i2c, stops) = make_i2c(vec![0xA1, 0xFF]);
            let mut t = 0;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x1C, AccessWidth::Word, 80, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, CR1_ACK | CR1_START, &mut ctx);
                i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, 0, &mut ctx); // ACK=0 before SR2
                let _ = i2c.read(0x14, AccessWidth::Word, &mut ctx);
                let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx); // clear ADDR
                i2c.write(0x00, AccessWidth::Word, CR1_STOP, &mut ctx);
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_RXNE,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let mut ctx = SimContext::new(
                t,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            assert_eq!(i2c.read(0x10, AccessWidth::Byte, &mut ctx), 0xA1);
            assert_eq!(*stops.lock().unwrap(), 1);
        }

        // 2-byte read (stm32f1xx-hal POS=1 sequence).
        {
            let (mut i2c, stops) = make_i2c(vec![0xB1, 0xB2, 0xFF]);
            let mut t = 0;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x1C, AccessWidth::Word, 80, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, CR1_START, &mut ctx);
                i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, CR1_POS | CR1_ACK, &mut ctx);
                let _ = i2c.read(0x14, AccessWidth::Word, &mut ctx);
                let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx); // clear ADDR
                i2c.write(0x00, AccessWidth::Word, CR1_POS, &mut ctx); // ACK=0, keep POS=1
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_BTF,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let mut ctx = SimContext::new(
                t,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            i2c.write(0x00, AccessWidth::Word, CR1_POS | CR1_STOP, &mut ctx);
            let b0 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
            assert_eq!(*stops.lock().unwrap(), 0);
            let b1 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
            assert_eq!([b0, b1], [0xB1, 0xB2]);
            assert_eq!(*stops.lock().unwrap(), 1);
        }

        // 3-byte read (RM0008 §26.3.3 Method 2).
        {
            let (mut i2c, stops) = make_i2c(vec![0xC1, 0xC2, 0xC3, 0xFF]);
            let mut t = 0;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x1C, AccessWidth::Word, 80, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, CR1_ACK | CR1_START, &mut ctx);
                i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
                let _ = i2c.read(0x14, AccessWidth::Word, &mut ctx);
                let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx);
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_BTF,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let b0;
            let b1;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x00, AccessWidth::Word, 0, &mut ctx); // ACK=0
                b0 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
                i2c.write(0x00, AccessWidth::Word, CR1_STOP, &mut ctx);
                b1 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
                assert_eq!(*stops.lock().unwrap(), 0);
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_RXNE,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let mut ctx = SimContext::new(
                t,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            let b2 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
            assert_eq!([b0, b1, b2], [0xC1, 0xC2, 0xC3]);
            assert_eq!(*stops.lock().unwrap(), 1);
        }

        // 4-byte read (RM0008 §26.3.3 Method 2).
        {
            let (mut i2c, stops) = make_i2c(vec![0xD1, 0xD2, 0xD3, 0xD4, 0xFF]);
            let mut t = 0;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x1C, AccessWidth::Word, 80, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, CR1_ACK | CR1_START, &mut ctx);
                i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
                let _ = i2c.read(0x14, AccessWidth::Word, &mut ctx);
                let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx);
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_RXNE,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let b0 = {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8
            };
            wait_sr1_flag(
                &mut i2c,
                SR1_BTF,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let b1;
            let b2;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x00, AccessWidth::Word, 0, &mut ctx); // ACK=0
                b1 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
                i2c.write(0x00, AccessWidth::Word, CR1_STOP, &mut ctx);
                b2 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
                assert_eq!(*stops.lock().unwrap(), 0);
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_RXNE,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let mut ctx = SimContext::new(
                t,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            let b3 = i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8;
            assert_eq!([b0, b1, b2, b3], [0xD1, 0xD2, 0xD3, 0xD4]);
            assert_eq!(*stops.lock().unwrap(), 1);
        }

        // 4-byte simple polling read (stm32f4xx-hal style: ACK=0 + STOP before final read).
        {
            let (mut i2c, stops) = make_i2c(vec![0xE1, 0xE2, 0xE3, 0xE4, 0xFF]);
            let mut t = 0;
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x1C, AccessWidth::Word, 80, &mut ctx);
                i2c.write(0x00, AccessWidth::Word, CR1_ACK | CR1_START, &mut ctx);
                i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
                let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx);
            }
            let mut out = Vec::new();
            for _ in 0..3 {
                wait_sr1_flag(
                    &mut i2c,
                    SR1_RXNE,
                    &mut t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    &mut stop,
                );
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                out.push(i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8);
            }
            {
                let mut ctx = SimContext::new(
                    t,
                    &mut clocks,
                    &mut sched,
                    &mut intc,
                    PeriphId(0),
                    &mut stop,
                    None,
                );
                i2c.write(0x00, AccessWidth::Word, CR1_STOP, &mut ctx); // ACK=0 | STOP=1
            }
            wait_sr1_flag(
                &mut i2c,
                SR1_RXNE,
                &mut t,
                &mut clocks,
                &mut sched,
                &mut intc,
                &mut stop,
            );
            let mut ctx = SimContext::new(
                t,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            out.push(i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8);
            assert_eq!(out, vec![0xE1, 0xE2, 0xE3, 0xE4]);
            assert_eq!(*stops.lock().unwrap(), 1);
        }
    }
}
