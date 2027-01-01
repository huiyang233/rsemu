//! ESP32 Wi-Fi MAC peripheral model (`0x6003_3000`, size `0x1000`, IRQ `0` on ESP32-C3).
//!
//! Register layout is inspired by `qemu-esp` (`esp32_wifi`) and `esp32-open-mac`:
//! - `0x00C`: `INT_STATUS` (RO; bit 0 = TX complete, bit 1 = RX complete)
//! - `0x010`: `INT_CLR` (W1C)
//! - `0x014`: `INT_ENA` (RW)
//! - `0x040`: `MAC_ADDR0_LOW` (bytes `[0..4]` LE)
//! - `0x044`: `MAC_ADDR0_HIGH` (bytes `[4..6]` in low 16 bits LE)
//! - `0x080`: `CHANNEL` (2.4 GHz channel `1..=14`)
//! - `0x084`: `RX_CTRL` (bit 0 = RX enable)
//! - `0x088`: `RX_BASE` (head of RX DMA descriptor ring)
//! - `0x08C`: `RX_NEXT` (next free RX DMA descriptor pointer)
//! - `0x090`: `RX_LAST` (most recently completed RX DMA descriptor pointer)
//! - `0x0C0`: `TX_SLOT0_CONFIG` (RW)
//! - `0x0C4`: `TX_SLOT0_PLCP0` (TX DMA descriptor head pointer)
//! - `0x0C8`: `TX_SLOT0_PLCP1` (RW metadata)
//! - `0x0CC`: `TX_SLOT0_START` (write bit 0 = 1 to trigger TX DMA; auto-clears bit 0)
//! - `0x0D0`: `TX_DMA_COMPLETE` (bit 0 set on slot 0 TX completion; W1C)
//!
//! DMA descriptor format (`lldesc_t`, 12 bytes LE):
//! - `+0x00` `word0`: `size[11:0] | length[23:12] | offset[28:24] | sosf[29] | eof[30] | owner[31]`
//! - `+0x04` `buf_ptr`: buffer physical address
//! - `+0x08` `next_ptr`: next descriptor physical address (`0` ends chain)
//!
//! RX frames are preceded by a 28-byte ESP32-C3 `wifi_pkt_rx_ctrl_t` header:
//! - Word 0 (`0..4`):   bits `[7:0]` = signed `rssi` (i8)
//! - Word 2 (`8..12`):  bits `[19:16]` = `channel` (4-bit)
//! - Word 3 (`12..16`): `timestamp` in microseconds
//! - Word 6 (`24..28`): bits `[11:0]` = `sig_len` (raw 802.11 frame length)

use std::collections::{HashMap, HashSet};

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, WifiMedium, WifiRxFrame,
    ms_to_ps,
};
use tracing::debug;

use crate::{extract_read, merge_write};

/// WDEV live microsecond system time register (RO, derived from global virtual time).
pub const REG_WDEV_SYS_TIME: u64 = 0x004;
/// Interrupt status register offset (RO).
pub const REG_INT_STATUS: u64 = 0x00C;
/// Interrupt clear register offset (W1C).
pub const REG_INT_CLR: u64 = 0x010;
/// Interrupt enable register offset (RW).
pub const REG_INT_ENA: u64 = 0x014;
/// Station/AP MAC address low 32 bits (`bytes[0..4]` LE).
pub const REG_MAC_ADDR0_LOW: u64 = 0x040;
/// Station/AP MAC address high 16 bits (`bytes[4..6]` LE in bits `15:0`).
pub const REG_MAC_ADDR0_HIGH: u64 = 0x044;
/// Active 2.4 GHz channel register (`1..=14`).
pub const REG_CHANNEL: u64 = 0x080;
/// RX control register (bit 0 = enable RX polling).
pub const REG_RX_CTRL: u64 = 0x084;
/// RX DMA descriptor ring base address.
pub const REG_RX_BASE: u64 = 0x088;
/// Next free RX DMA descriptor address.
pub const REG_RX_NEXT: u64 = 0x08C;
/// Most recently completed RX DMA descriptor address.
pub const REG_RX_LAST: u64 = 0x090;
/// TX slot 0 config register.
pub const REG_TX_SLOT0_CONFIG: u64 = 0x0C0;
/// TX slot 0 DMA descriptor head pointer (`lldesc_t *`).
pub const REG_TX_SLOT0_PLCP0: u64 = 0x0C4;
/// TX slot 0 PLCP1 / rate metadata register.
pub const REG_TX_SLOT0_PLCP1: u64 = 0x0C8;
/// TX slot 0 start trigger register (bit 0 triggers TX DMA).
pub const REG_TX_SLOT0_START: u64 = 0x0CC;
/// TX DMA completion status register (bit 0 = slot 0 done, W1C).
pub const REG_TX_DMA_COMPLETE: u64 = 0x0D0;
/// ESP32-C3 WDEV compatibility alias for `REG_RX_BASE`.
pub const WDEV_RXBASE_ALIAS: u64 = 0x098;
/// ESP32-C3 WDEV compatibility alias for `REG_RX_NEXT`.
pub const WDEV_RXNEXT_ALIAS: u64 = 0x09C;
/// ESP32-C3 WDEV compatibility alias for `REG_RX_LAST`.
pub const WDEV_RXLAST_ALIAS: u64 = 0x0A0;
/// ESP32-C3 WDEV compatibility alias for `REG_INT_ENA`.
pub const WDEV_INT_ENA_ALIAS: u64 = 0xC44;
/// ESP32-C3 WDEV compatibility alias for `REG_INT_STATUS`.
pub const WDEV_INT_STATUS_ALIAS: u64 = 0xC48;
/// ESP32-C3 WDEV compatibility alias for `REG_INT_CLR`.
pub const WDEV_INT_CLR_ALIAS: u64 = 0xC4C;

/// Interrupt bit raised when a TX DMA frame completes.
pub const INT_TX_COMPLETE: u32 = 1 << 0;
/// Interrupt bit raised when one or more RX DMA frames are delivered.
pub const INT_RX_COMPLETE: u32 = 1 << 1;

/// `REG_RX_CTRL` bit enabling periodic RX DMA polling.
pub const RX_CTRL_ENABLE: u32 = 1 << 0;
/// `REG_TX_SLOT0_START` bit triggering TX DMA transmission.
pub const TX_START_TRIGGER: u32 = 1 << 0;

/// Size in bytes of an ESP32 `lldesc_t` DMA descriptor.
pub const DMA_DESC_LEN: usize = 12;
/// Descriptor `size` field mask (bits `11:0`).
pub const DESC_SIZE_MASK: u32 = 0x0FFF;
/// Descriptor `length` field bit shift (bits `23:12`).
pub const DESC_LEN_SHIFT: u32 = 12;
/// Descriptor `length` field mask (bits `23:12`).
pub const DESC_LEN_MASK: u32 = 0x0FFF << DESC_LEN_SHIFT;
/// Descriptor end-of-frame bit (bit `30`).
pub const DESC_EOF: u32 = 1 << 30;
/// Descriptor hardware-ownership bit (bit `31`: `1` = MAC/DMA owns, `0` = CPU owns).
pub const DESC_OWNER: u32 = 1 << 31;

/// Length of the ESP32-C3 `wifi_pkt_rx_ctrl_t` header prepended to RX frames.
pub const RX_PKT_CTRL_LEN: usize = 28;

const TAG_RX_POLL: u32 = 1;
const RX_POLL_INTERVAL_PS: SimTimePs = ms_to_ps(1);
const MAX_RX_PER_TICK: usize = 4;
const MAX_DESC_CHAIN: usize = 64;
const MAX_FRAME_BYTES: usize = 4096;
const REG_SPACE_END: u64 = 0x1000;
const UNMODELED_LOG_STRIDE: u32 = 1024;

/// Encodes a 28-byte ESP32-C3 `wifi_pkt_rx_ctrl_t` header in little-endian layout.
pub fn encode_rx_ctrl(
    rssi: i8,
    channel: u8,
    sig_len: usize,
    timestamp_us: u32,
) -> [u8; RX_PKT_CTRL_LEN] {
    let mut hdr = [0u8; RX_PKT_CTRL_LEN];
    let word0 = u32::from(rssi as u8);
    let word2 = u32::from(channel & 0x0F) << 16;
    let word6 = (sig_len as u32) & DESC_SIZE_MASK;
    hdr[0..4].copy_from_slice(&word0.to_le_bytes());
    hdr[8..12].copy_from_slice(&word2.to_le_bytes());
    hdr[12..16].copy_from_slice(&timestamp_us.to_le_bytes());
    hdr[24..28].copy_from_slice(&word6.to_le_bytes());
    hdr
}

/// ESP32 Wi-Fi MAC peripheral with TX/RX DMA descriptor handling and coarse-grained RX polling.
pub struct Esp32WifiMac {
    name: String,
    irq_source: Option<u32>,
    medium: Option<Box<dyn WifiMedium>>,
    int_status: u32,
    int_ena: u32,
    mac_addr0_low: u32,
    mac_addr0_high: u32,
    channel: u8,
    rx_ctrl: u32,
    rx_enabled: bool,
    rx_base: u32,
    rx_next: u32,
    rx_last: u32,
    rx_poll_event: Option<EventToken>,
    tx_slot0_config: u32,
    tx_slot0_plcp0: u32,
    tx_slot0_plcp1: u32,
    tx_slot0_start: u32,
    tx_dma_complete: u32,
    other_regs: HashMap<u64, u32>,
    unmodeled_counts: HashMap<u64, u32>,
}

impl Esp32WifiMac {
    /// Creates a new ESP32 Wi-Fi MAC peripheral with optional IRQ source and wireless medium.
    pub fn new(
        name: impl Into<String>,
        irq_source: Option<u32>,
        medium: Option<Box<dyn WifiMedium>>,
    ) -> Self {
        Self {
            name: name.into(),
            irq_source,
            medium,
            int_status: 0,
            int_ena: 0,
            mac_addr0_low: 0,
            mac_addr0_high: 0,
            channel: 1,
            rx_ctrl: 0,
            rx_enabled: false,
            rx_base: 0,
            rx_next: 0,
            rx_last: 0,
            rx_poll_event: None,
            tx_slot0_config: 0,
            tx_slot0_plcp0: 0,
            tx_slot0_plcp1: 0,
            tx_slot0_start: 0,
            tx_dma_complete: 0,
            other_regs: HashMap::new(),
            unmodeled_counts: HashMap::new(),
        }
    }

    fn sync_irq(&self, ctx: &mut SimContext<'_>) {
        if let Some(irq) = self.irq_source {
            if (self.int_status & self.int_ena) != 0 {
                ctx.raise_irq(irq);
            } else {
                ctx.lower_irq(irq);
            }
        }
    }

    fn current_mac(&self) -> [u8; 6] {
        let lo = self.mac_addr0_low.to_le_bytes();
        let hi = self.mac_addr0_high.to_le_bytes();
        [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1]]
    }

    fn log_unmodeled(&mut self, op: &str, reg: u64, value: u32) {
        let count = self.unmodeled_counts.entry(reg).or_insert(0);
        *count = count.saturating_add(1);
        if *count == 1 || (*count).is_multiple_of(UNMODELED_LOG_STRIDE) {
            debug!(
                periph = %self.name,
                op,
                offset = format_args!("{reg:#06x}"),
                value = format_args!("{value:#010x}"),
                count = *count,
                "unmodeled WIFI_MAC register access"
            );
        }
    }

    fn handle_tx_trigger(&mut self, ctx: &mut SimContext<'_>) {
        let mut desc_addr = u64::from(self.tx_slot0_plcp0);
        if desc_addr == 0 {
            return;
        }
        let mut frame = Vec::new();
        let mut visited = HashSet::new();

        for _ in 0..MAX_DESC_CHAIN {
            if desc_addr == 0 || !visited.insert(desc_addr) {
                break;
            }
            let mut desc_bytes = [0u8; DMA_DESC_LEN];
            if let Err(err) = ctx.dma_read(desc_addr, &mut desc_bytes) {
                debug!(
                    periph = %self.name,
                    desc_addr = format_args!("{desc_addr:#010x}"),
                    %err,
                    "WIFI_MAC TX descriptor read failed"
                );
                break;
            }
            let word0 =
                u32::from_le_bytes([desc_bytes[0], desc_bytes[1], desc_bytes[2], desc_bytes[3]]);
            let buf_ptr =
                u32::from_le_bytes([desc_bytes[4], desc_bytes[5], desc_bytes[6], desc_bytes[7]]);
            let next_ptr =
                u32::from_le_bytes([desc_bytes[8], desc_bytes[9], desc_bytes[10], desc_bytes[11]]);

            if (word0 & DESC_OWNER) == 0 {
                break;
            }

            let len = ((word0 & DESC_LEN_MASK) >> DESC_LEN_SHIFT) as usize;
            if buf_ptr != 0 && len > 0 && frame.len() < MAX_FRAME_BYTES {
                let to_read = len.min(MAX_FRAME_BYTES - frame.len());
                let start = frame.len();
                frame.resize(start + to_read, 0);
                if let Err(err) = ctx.dma_read(u64::from(buf_ptr), &mut frame[start..]) {
                    frame.truncate(start);
                    debug!(
                        periph = %self.name,
                        buf_ptr = format_args!("{buf_ptr:#010x}"),
                        %err,
                        "WIFI_MAC TX buffer read failed"
                    );
                    break;
                }
            }

            let done_word0 = word0 & !DESC_OWNER;
            if let Err(err) = ctx.dma_write(desc_addr, &done_word0.to_le_bytes()) {
                debug!(
                    periph = %self.name,
                    desc_addr = format_args!("{desc_addr:#010x}"),
                    %err,
                    "WIFI_MAC TX descriptor writeback failed"
                );
                break;
            }

            if (word0 & DESC_EOF) != 0 || next_ptr == 0 {
                break;
            }
            desc_addr = u64::from(next_ptr);
        }

        if !frame.is_empty()
            && let Some(medium) = self.medium.as_mut()
        {
            medium.tx_frame(self.channel, &frame);
        }
        self.tx_slot0_start &= !TX_START_TRIGGER;
        self.tx_dma_complete |= TX_START_TRIGGER;
        self.int_status |= INT_TX_COMPLETE;
        self.sync_irq(ctx);
    }

    fn deliver_rx_frame(&mut self, frame: &WifiRxFrame, ctx: &mut SimContext<'_>) -> bool {
        let desc_addr = u64::from(self.rx_next);
        if desc_addr == 0 {
            return false;
        }
        let mut desc_bytes = [0u8; DMA_DESC_LEN];
        if let Err(err) = ctx.dma_read(desc_addr, &mut desc_bytes) {
            debug!(
                periph = %self.name,
                desc_addr = format_args!("{desc_addr:#010x}"),
                %err,
                "WIFI_MAC RX descriptor read failed"
            );
            return false;
        }
        let word0 =
            u32::from_le_bytes([desc_bytes[0], desc_bytes[1], desc_bytes[2], desc_bytes[3]]);
        let buf_ptr =
            u32::from_le_bytes([desc_bytes[4], desc_bytes[5], desc_bytes[6], desc_bytes[7]]);
        let next_ptr =
            u32::from_le_bytes([desc_bytes[8], desc_bytes[9], desc_bytes[10], desc_bytes[11]]);

        if (word0 & DESC_OWNER) == 0 || buf_ptr == 0 {
            return false;
        }
        let buf_size = (word0 & DESC_SIZE_MASK) as usize;
        if buf_size < RX_PKT_CTRL_LEN {
            return false;
        }

        let timestamp_us = (ctx.now_ps() / 1_000_000) as u32;
        let hdr = encode_rx_ctrl(frame.rssi, frame.channel, frame.data.len(), timestamp_us);
        let max_frame_len = (buf_size - RX_PKT_CTRL_LEN).min(MAX_FRAME_BYTES - RX_PKT_CTRL_LEN);
        let copy_len = frame.data.len().min(max_frame_len);
        let total_len = RX_PKT_CTRL_LEN + copy_len;

        let mut payload = Vec::with_capacity(total_len);
        payload.extend_from_slice(&hdr);
        payload.extend_from_slice(&frame.data[..copy_len]);

        if let Err(err) = ctx.dma_write(u64::from(buf_ptr), &payload) {
            debug!(
                periph = %self.name,
                buf_ptr = format_args!("{buf_ptr:#010x}"),
                %err,
                "WIFI_MAC RX buffer write failed"
            );
            return false;
        }

        let new_word0 = (word0 & !(DESC_OWNER | DESC_LEN_MASK))
            | DESC_EOF
            | (((total_len as u32) & DESC_SIZE_MASK) << DESC_LEN_SHIFT);
        if let Err(err) = ctx.dma_write(desc_addr, &new_word0.to_le_bytes()) {
            debug!(
                periph = %self.name,
                desc_addr = format_args!("{desc_addr:#010x}"),
                %err,
                "WIFI_MAC RX descriptor writeback failed"
            );
            return false;
        }

        self.rx_last = self.rx_next;
        self.rx_next = if next_ptr != 0 {
            next_ptr
        } else {
            self.rx_base
        };
        true
    }
}

impl MmioPeripheral for Esp32WifiMac {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            REG_WDEV_SYS_TIME => (ctx.now_ps() / 1_000_000) as u32,
            REG_INT_STATUS | WDEV_INT_STATUS_ALIAS => self.int_status,
            REG_INT_CLR | WDEV_INT_CLR_ALIAS => 0,
            REG_INT_ENA | WDEV_INT_ENA_ALIAS => self.int_ena,
            REG_MAC_ADDR0_LOW => self.mac_addr0_low,
            REG_MAC_ADDR0_HIGH => self.mac_addr0_high,
            REG_CHANNEL => u32::from(self.channel),
            REG_RX_CTRL => self.rx_ctrl,
            REG_RX_BASE | WDEV_RXBASE_ALIAS => self.rx_base,
            REG_RX_NEXT | WDEV_RXNEXT_ALIAS => self.rx_next,
            REG_RX_LAST | WDEV_RXLAST_ALIAS => self.rx_last,
            REG_TX_SLOT0_CONFIG => self.tx_slot0_config,
            REG_TX_SLOT0_PLCP0 => self.tx_slot0_plcp0,
            REG_TX_SLOT0_PLCP1 => self.tx_slot0_plcp1,
            REG_TX_SLOT0_START => self.tx_slot0_start,
            REG_TX_DMA_COMPLETE => self.tx_dma_complete,
            _ if reg < REG_SPACE_END => {
                let v = self.other_regs.get(&reg).copied().unwrap_or(0);
                self.log_unmodeled("read", reg, v);
                v
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            REG_WDEV_SYS_TIME | REG_INT_STATUS | WDEV_INT_STATUS_ALIAS => {}
            REG_INT_CLR | WDEV_INT_CLR_ALIAS => {
                let clr = merge_write(0, offset, width, value);
                self.int_status &= !clr;
                self.sync_irq(ctx);
            }
            REG_INT_ENA | WDEV_INT_ENA_ALIAS => {
                self.int_ena = merge_write(self.int_ena, offset, width, value);
                self.sync_irq(ctx);
            }
            REG_MAC_ADDR0_LOW => {
                self.mac_addr0_low = merge_write(self.mac_addr0_low, offset, width, value);
                let mac = self.current_mac();
                if let Some(medium) = self.medium.as_mut() {
                    medium.set_mac(mac);
                }
            }
            REG_MAC_ADDR0_HIGH => {
                self.mac_addr0_high =
                    merge_write(self.mac_addr0_high, offset, width, value) & 0xFFFF;
                let mac = self.current_mac();
                if let Some(medium) = self.medium.as_mut() {
                    medium.set_mac(mac);
                }
            }
            REG_CHANNEL => {
                let next = merge_write(u32::from(self.channel), offset, width, value);
                self.channel = (next & 0xFF) as u8;
                if let Some(medium) = self.medium.as_mut() {
                    medium.set_channel(self.channel);
                }
            }
            REG_RX_CTRL => {
                self.rx_ctrl = merge_write(self.rx_ctrl, offset, width, value);
                let enable = (self.rx_ctrl & RX_CTRL_ENABLE) != 0;
                if enable && !self.rx_enabled {
                    self.rx_enabled = true;
                    if self.medium.is_some() && self.rx_poll_event.is_none() {
                        self.rx_poll_event =
                            Some(ctx.schedule_after(RX_POLL_INTERVAL_PS, TAG_RX_POLL));
                    }
                } else if !enable && self.rx_enabled {
                    self.rx_enabled = false;
                    if let Some(tok) = self.rx_poll_event.take() {
                        ctx.cancel_event(tok);
                    }
                }
            }
            REG_RX_BASE | WDEV_RXBASE_ALIAS => {
                self.rx_base = merge_write(self.rx_base, offset, width, value);
                if self.rx_next == 0 {
                    self.rx_next = self.rx_base;
                }
            }
            REG_RX_NEXT | WDEV_RXNEXT_ALIAS => {
                self.rx_next = merge_write(self.rx_next, offset, width, value);
            }
            REG_RX_LAST | WDEV_RXLAST_ALIAS => {
                self.rx_last = merge_write(self.rx_last, offset, width, value);
            }
            REG_TX_SLOT0_CONFIG => {
                self.tx_slot0_config = merge_write(self.tx_slot0_config, offset, width, value);
            }
            REG_TX_SLOT0_PLCP0 => {
                self.tx_slot0_plcp0 = merge_write(self.tx_slot0_plcp0, offset, width, value);
            }
            REG_TX_SLOT0_PLCP1 => {
                self.tx_slot0_plcp1 = merge_write(self.tx_slot0_plcp1, offset, width, value);
            }
            REG_TX_SLOT0_START => {
                self.tx_slot0_start = merge_write(self.tx_slot0_start, offset, width, value);
                if (self.tx_slot0_start & TX_START_TRIGGER) != 0 {
                    self.handle_tx_trigger(ctx);
                }
            }
            REG_TX_DMA_COMPLETE => {
                let clr = merge_write(0, offset, width, value);
                self.tx_dma_complete &= !clr;
            }
            _ if reg < REG_SPACE_END => {
                let cur = self.other_regs.get(&reg).copied().unwrap_or(0);
                let next = merge_write(cur, offset, width, value);
                self.other_regs.insert(reg, next);
                self.log_unmodeled("write", reg, next);
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag != TAG_RX_POLL {
            return;
        }
        self.rx_poll_event = None;
        if !self.rx_enabled || self.medium.is_none() {
            return;
        }

        let mut received_any = false;
        for _ in 0..MAX_RX_PER_TICK {
            let frame = match self.medium.as_mut() {
                Some(m) => m.poll_rx(ctx.now_ps()),
                None => None,
            };
            let Some(frame) = frame else {
                break;
            };
            if self.deliver_rx_frame(&frame, ctx) {
                received_any = true;
            } else {
                break;
            }
        }

        if received_any {
            self.int_status |= INT_RX_COMPLETE;
            self.sync_irq(ctx);
        }

        if self.rx_enabled && self.medium.is_some() {
            self.rx_poll_event = Some(ctx.schedule_after(RX_POLL_INTERVAL_PS, TAG_RX_POLL));
        }
    }

    fn reset(&mut self) {
        self.int_status = 0;
        self.int_ena = 0;
        self.mac_addr0_low = 0;
        self.mac_addr0_high = 0;
        self.channel = 1;
        self.rx_ctrl = 0;
        self.rx_enabled = false;
        self.rx_base = 0;
        self.rx_next = 0;
        self.rx_last = 0;
        self.rx_poll_event = None;
        self.tx_slot0_config = 0;
        self.tx_slot0_plcp0 = 0;
        self.tx_slot0_plcp1 = 0;
        self.tx_slot0_start = 0;
        self.tx_dma_complete = 0;
        self.other_regs.clear();
        self.unmodeled_counts.clear();
        if let Some(medium) = self.medium.as_mut() {
            medium.reset();
        }
    }
}
