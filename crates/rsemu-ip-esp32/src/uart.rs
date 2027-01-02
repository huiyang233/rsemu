//! ESP32-C3 UART IP block (UART0 `0x6000_0000`, UART1 `0x6001_0000`).
//!
//! Reference: ESP32-C3 TRM Chapter 26 (UART Controller).
//! Registers: `0x00` FIFO, `0x04` INT_RAW, `0x08` INT_ST, `0x0C` INT_ENA, `0x10` INT_CLR (W1C),
//! `0x14` CLKDIV, `0x1C` STATUS, `0x20` CONF0, `0x24` CONF1.

use std::collections::VecDeque;

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, UartDevice, cycles_to_ps,
};

use crate::{extract_read, merge_write};

const INT_RXFIFO_FULL: u32 = 1 << 0;
const INT_TXFIFO_EMPTY: u32 = 1 << 1;
const INT_TX_DONE: u32 = 1 << 14;
const TAG_TX_DONE: u32 = 1;

/// ESP32-C3 UART peripheral with lazy baud-rate timing and `UartDevice` attachment.
pub struct Esp32C3Uart {
    name: String,
    clock_domain: String,
    irq_source: Option<u32>,
    device: Option<Box<dyn UartDevice>>,
    int_raw: u32,
    int_ena: u32,
    clkdiv: u32,
    conf0: u32,
    conf1: u32,
    rx_fifo: VecDeque<u8>,
    tx_done_ps: SimTimePs,
    tx_event: Option<EventToken>,
}

impl Esp32C3Uart {
    /// Creates a new ESP32-C3 UART peripheral instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq_source: Option<u32>,
        device: Option<Box<dyn UartDevice>>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq_source,
            device,
            int_raw: INT_TXFIFO_EMPTY,
            int_ena: 0,
            clkdiv: 0x0000_02B6, // ~115200 @ 80MHz default
            conf0: 0,
            conf1: 0,
            rx_fifo: VecDeque::new(),
            tx_done_ps: 0,
            tx_event: None,
        }
    }

    fn frame_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let clk = ctx.clock_hz(&self.clock_domain).max(1);
        // ESP32 TRM UART_CLKDIV_REG: bits 11:0 = integer divider, bits 23:20 = fractional (1/16).
        let div_int = u64::from(self.clkdiv & 0xFFF).max(1);
        let div_frag = u64::from((self.clkdiv >> 20) & 0xF);
        let total_sixteenths = div_int.saturating_mul(16).saturating_add(div_frag).max(1);
        let baud = clk.saturating_mul(16) / total_sixteenths;
        cycles_to_ps(10, baud.max(1)).max(1)
    }

    fn pump_rx(&mut self) {
        if let Some(dev) = self.device.as_mut() {
            while self.rx_fifo.len() < 128 {
                match dev.poll_rx() {
                    Some(b) => self.rx_fifo.push_back(b),
                    None => break,
                }
            }
        }
        if !self.rx_fifo.is_empty() {
            self.int_raw |= INT_RXFIFO_FULL;
        }
    }

    fn update_tx_done(&mut self, ctx: &SimContext<'_>) {
        if ctx.now_ps() >= self.tx_done_ps {
            self.int_raw |= INT_TXFIFO_EMPTY | INT_TX_DONE;
        }
    }
}

impl MmioPeripheral for Esp32C3Uart {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        self.pump_rx();
        self.update_tx_done(ctx);
        let word = match reg {
            0x00 => {
                let b = self.rx_fifo.pop_front().unwrap_or(0);
                if self.rx_fifo.is_empty() {
                    self.int_raw &= !INT_RXFIFO_FULL;
                }
                u32::from(b)
            }
            0x04 => self.int_raw,
            0x08 => self.int_raw & self.int_ena,
            0x0C => self.int_ena,
            0x14 => self.clkdiv,
            0x1C => {
                let rx_cnt = (self.rx_fifo.len().min(0x3FF)) as u32;
                let tx_cnt = if ctx.now_ps() < self.tx_done_ps {
                    1u32
                } else {
                    0
                };
                rx_cnt | (tx_cnt << 16)
            }
            0x20 => self.conf0,
            0x24 => self.conf1,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                let byte = (value & 0xFF) as u8;
                if let Some(dev) = self.device.as_mut() {
                    dev.on_tx(byte);
                }
                let frame_ps = self.frame_time_ps(ctx);
                let start = ctx.now_ps().max(self.tx_done_ps);
                self.tx_done_ps = start.saturating_add(frame_ps);
                self.int_raw &= !(INT_TXFIFO_EMPTY | INT_TX_DONE);
                if (self.int_ena & (INT_TXFIFO_EMPTY | INT_TX_DONE)) != 0 {
                    if let Some(tok) = self.tx_event.take() {
                        ctx.cancel_event(tok);
                    }
                    let delay = self.tx_done_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.tx_event = Some(ctx.schedule_after(delay, TAG_TX_DONE));
                }
            }
            0x0C => {
                self.int_ena = merge_write(self.int_ena, offset, width, value);
                self.pump_rx();
                self.update_tx_done(ctx);
                if let Some(src) = self.irq_source {
                    if (self.int_raw & self.int_ena) != 0 {
                        ctx.raise_irq(src);
                    } else {
                        ctx.lower_irq(src);
                    }
                }
            }
            0x10 => {
                // INT_CLR (W1C)
                let clr = merge_write(0, offset, width, value);
                self.int_raw &= !clr;
                if (self.int_raw & self.int_ena) == 0
                    && let Some(src) = self.irq_source
                {
                    ctx.lower_irq(src);
                }
            }
            0x14 => self.clkdiv = merge_write(self.clkdiv, offset, width, value),
            0x20 => self.conf0 = merge_write(self.conf0, offset, width, value),
            0x24 => self.conf1 = merge_write(self.conf1, offset, width, value),
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag == TAG_TX_DONE {
            self.tx_event = None;
            self.int_raw |= INT_TXFIFO_EMPTY | INT_TX_DONE;
            if (self.int_raw & self.int_ena) != 0
                && let Some(src) = self.irq_source
            {
                ctx.raise_irq(src);
            }
        }
    }

    fn poll_external(&mut self, ctx: &mut SimContext<'_>) {
        let was_empty = self.rx_fifo.is_empty();
        self.pump_rx();
        if was_empty
            && !self.rx_fifo.is_empty()
            && (self.int_raw & self.int_ena) != 0
            && let Some(src) = self.irq_source
        {
            ctx.raise_irq(src);
        }
    }

    fn reset(&mut self) {
        self.int_raw = INT_TXFIFO_EMPTY;
        self.int_ena = 0;
        self.clkdiv = 0x0000_02B6;
        self.conf0 = 0;
        self.conf1 = 0;
        self.rx_fifo.clear();
        self.tx_done_ps = 0;
        self.tx_event = None;
        if let Some(dev) = self.device.as_mut() {
            dev.reset();
        }
    }
}
