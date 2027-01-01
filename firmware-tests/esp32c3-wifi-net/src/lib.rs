#![no_std]

pub mod crypto;

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, compiler_fence};

use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

// ---------------------------------------------------------------------------
// ESP32-C3 hardware addresses (configs/soc/esp32/esp32c3.json)
// ---------------------------------------------------------------------------

pub const UART0_BASE: usize = 0x6000_0000;
pub const EFUSE_MAC_WORD0: usize = 0x6000_8844;
pub const EFUSE_MAC_WORD1: usize = 0x6000_8848;
pub const SYSTIMER_BASE: usize = 0x6002_3000;
pub const WIFI_MAC_BASE: usize = 0x6003_3000;

// DRAM mailboxes
pub const RESULT_ADDR: usize = 0x3FCD_F000;
pub const HOST_PORT_MAILBOX: usize = 0x3FCD_F800;

pub const DEFAULT_HOST_PORT: u16 = 18080;
pub const DEFAULT_MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x12, 0x34, 0x56];

pub const RESULT_PANIC: u32 = 0xDEAD_BAD0;
pub const RESULT_STA_OK: u32 = 0xCAFE_57A0;
pub const RESULT_SOFTAP_OK: u32 = 0xCAFE_A900;

// SYSTIMER registers (16 MHz fixed counter)
const SYSTIMER_UNIT0_OP: usize = SYSTIMER_BASE + 0x004;
const SYSTIMER_UNIT0_VALUE_HI: usize = SYSTIMER_BASE + 0x040;
const SYSTIMER_UNIT0_VALUE_LO: usize = SYSTIMER_BASE + 0x044;
const SYSTIMER_TICKS_PER_US: u64 = 16;
const SYSTIMER_TICKS_PER_MS: u64 = 16_000;

// WIFI_MAC register offsets (crates/rsemu-ip-esp32/src/wifi_mac.rs)
pub const REG_INT_STATUS: usize = 0x00C;
pub const REG_INT_CLR: usize = 0x010;
pub const REG_INT_ENA: usize = 0x014;
pub const REG_MAC_ADDR0_LOW: usize = 0x040;
pub const REG_MAC_ADDR0_HIGH: usize = 0x044;
pub const REG_CHANNEL: usize = 0x080;
pub const REG_RX_CTRL: usize = 0x084;
pub const REG_RX_BASE: usize = 0x088;
pub const REG_RX_NEXT: usize = 0x08C;
pub const REG_RX_LAST: usize = 0x090;
pub const REG_TX_SLOT0_CONFIG: usize = 0x0C0;
pub const REG_TX_SLOT0_PLCP0: usize = 0x0C4;
pub const REG_TX_SLOT0_PLCP1: usize = 0x0C8;
pub const REG_TX_SLOT0_START: usize = 0x0CC;
pub const REG_TX_DMA_COMPLETE: usize = 0x0D0;

pub const INT_TX_COMPLETE: u32 = 1 << 0;
pub const INT_RX_COMPLETE: u32 = 1 << 1;

pub const RX_CTRL_ENABLE: u32 = 1 << 0;
pub const TX_START_TRIGGER: u32 = 1 << 0;

pub const DESC_SIZE_MASK: u32 = 0x0FFF;
pub const DESC_LEN_SHIFT: u32 = 12;
pub const DESC_LEN_MASK: u32 = 0x0FFF << DESC_LEN_SHIFT;
pub const DESC_EOF: u32 = 1 << 30;
pub const DESC_OWNER: u32 = 1 << 31;

pub const RX_PKT_CTRL_LEN: usize = 28;
pub const RX_RING_LEN: usize = 8;
pub const DMA_BUF_SIZE: usize = 1600;
pub const MAX_ETH_LEN: usize = 1536;
pub const ETH_MTU_WITH_HDR: usize = 1514;
pub const RX_QUEUE_DEPTH: usize = 4;

// ---------------------------------------------------------------------------
// Startup, trap stub, and panic handler
// ---------------------------------------------------------------------------

global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    li sp, 0x3FCDFF00
    la t0, _trap_entry
    csrw mtvec, t0
    la t0, __bss_start
    la t1, __bss_end
1:
    bgeu t0, t1, 2f
    sw zero, 0(t0)
    addi t0, t0, 4
    j 1b
2:
    call fw_main
3:
    wfi
    j 3b

    .section .text.trap, "ax"
    .align 4
    .global _trap_entry
_trap_entry:
    mret
    "#
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    uart_puts("PANIC\n");
    write_result(RESULT_PANIC);
    idle_forever()
}

pub fn idle_forever() -> ! {
    loop {
        unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
    }
}

/// Interior-mutable static storage without `static mut` references (Rust 2024 clean).
#[repr(transparent)]
pub struct StaticCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for StaticCell<T> {}

impl<T> StaticCell<T> {
    pub const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    pub fn get(&self) -> *mut T {
        self.0.get()
    }
}

// ---------------------------------------------------------------------------
// Mailboxes, UART0, EFUSE, and SYSTIMER helpers
// ---------------------------------------------------------------------------

#[inline]
pub fn write_result(value: u32) {
    unsafe { write_volatile(RESULT_ADDR as *mut u32, value) };
}

#[inline]
pub fn read_host_port() -> u16 {
    let raw = unsafe { read_volatile(HOST_PORT_MAILBOX as *const u32) };
    if raw == 0 || raw > u16::MAX as u32 {
        DEFAULT_HOST_PORT
    } else {
        raw as u16
    }
}

#[inline]
pub fn uart_putc(b: u8) {
    unsafe { write_volatile(UART0_BASE as *mut u32, u32::from(b)) };
}

pub fn uart_puts(s: &str) {
    for b in s.bytes() {
        uart_putc(b);
    }
}

pub fn uart_put_u32(mut v: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    if v == 0 {
        uart_putc(b'0');
        return;
    }
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    for &b in &buf[i..] {
        uart_putc(b);
    }
}

pub fn uart_put_ipv4(ip: [u8; 4]) {
    uart_put_u32(u32::from(ip[0]));
    uart_putc(b'.');
    uart_put_u32(u32::from(ip[1]));
    uart_putc(b'.');
    uart_put_u32(u32::from(ip[2]));
    uart_putc(b'.');
    uart_put_u32(u32::from(ip[3]));
}

/// Prints a byte slice sanitized onto a single line (trims outer whitespace, maps CR/LF/ctrl to space).
pub fn uart_put_bytes_sanitized(bytes: &[u8]) {
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && matches!(bytes[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    while end > start && matches!(bytes[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    for &b in &bytes[start..end] {
        if (0x20..=0x7E).contains(&b) {
            uart_putc(b);
        } else {
            uart_putc(b' ');
        }
    }
}

/// Reads the ESP32-C3 factory MAC from eFuse BLOCK1 (`0x6000_8844` / `0x6000_8848`),
/// falling back to `DEFAULT_MAC` if unset or multicast.
pub fn read_efuse_mac() -> [u8; 6] {
    let w0 = unsafe { read_volatile(EFUSE_MAC_WORD0 as *const u32) }.to_le_bytes();
    let w1 = unsafe { read_volatile(EFUSE_MAC_WORD1 as *const u32) }.to_le_bytes();
    let mac = [w1[1], w1[0], w0[3], w0[2], w0[1], w0[0]];
    if mac == [0; 6] || (mac[0] & 0x01) != 0 {
        DEFAULT_MAC
    } else {
        mac
    }
}

/// Latches and returns the 52-bit SYSTIMER UNIT0 counter at 16 MHz.
#[inline]
pub fn systimer_ticks() -> u64 {
    unsafe {
        write_volatile(SYSTIMER_UNIT0_OP as *mut u32, 1 << 30);
        let hi = read_volatile(SYSTIMER_UNIT0_VALUE_HI as *const u32) & 0x000F_FFFF;
        let lo = read_volatile(SYSTIMER_UNIT0_VALUE_LO as *const u32);
        (u64::from(hi) << 32) | u64::from(lo)
    }
}

#[inline]
pub fn systimer_us() -> u64 {
    systimer_ticks() / SYSTIMER_TICKS_PER_US
}

#[inline]
pub fn systimer_ms() -> u64 {
    systimer_ticks() / SYSTIMER_TICKS_PER_MS
}

#[inline]
pub fn now_instant() -> Instant {
    Instant::from_millis(systimer_ms() as i64)
}

#[inline]
pub fn spin_pause(iters: u32) {
    for _ in 0..iters {
        unsafe { asm!("nop", options(nomem, nostack, preserves_flags)) };
    }
}

// ---------------------------------------------------------------------------
// WIFI_MAC bare-metal DMA driver (0x6003_3000)
// ---------------------------------------------------------------------------

#[repr(C, align(4))]
#[derive(Clone, Copy)]
pub struct Lldesc {
    pub word0: u32,
    pub buf_ptr: u32,
    pub next_ptr: u32,
}

impl Lldesc {
    pub const fn zeroed() -> Self {
        Self {
            word0: 0,
            buf_ptr: 0,
            next_ptr: 0,
        }
    }
}

#[repr(C, align(4))]
struct WifiDmaPool {
    tx_desc: Lldesc,
    tx_buf: [u8; DMA_BUF_SIZE],
    rx_descs: [Lldesc; RX_RING_LEN],
    rx_bufs: [[u8; DMA_BUF_SIZE]; RX_RING_LEN],
}

impl WifiDmaPool {
    const fn new() -> Self {
        Self {
            tx_desc: Lldesc::zeroed(),
            tx_buf: [0u8; DMA_BUF_SIZE],
            rx_descs: [Lldesc::zeroed(); RX_RING_LEN],
            rx_bufs: [[0u8; DMA_BUF_SIZE]; RX_RING_LEN],
        }
    }
}

static WIFI_DMA: StaticCell<WifiDmaPool> = StaticCell::new(WifiDmaPool::new());

#[inline]
fn wifi_write(offset: usize, val: u32) {
    unsafe { write_volatile((WIFI_MAC_BASE + offset) as *mut u32, val) };
}

#[inline]
fn wifi_read(offset: usize) -> u32 {
    unsafe { read_volatile((WIFI_MAC_BASE + offset) as *const u32) }
}

pub struct WifiMac {
    mac: [u8; 6],
    rx_cursor: usize,
    seq_num: u16,
}

impl WifiMac {
    /// Initializes the `WIFI_MAC` peripheral and circular 8-entry RX DMA descriptor ring.
    pub fn init(mac: [u8; 6], channel: u8) -> Self {
        wifi_write(REG_RX_CTRL, 0);
        wifi_write(REG_INT_ENA, 0);
        wifi_write(REG_INT_CLR, 0xFFFF_FFFF);
        wifi_write(REG_TX_DMA_COMPLETE, TX_START_TRIGGER);

        let pool = WIFI_DMA.get();
        let rx_head = unsafe { (*pool).rx_descs.as_ptr() as u32 };
        unsafe {
            write_volatile(&raw mut (*pool).tx_desc.word0, 0);
            write_volatile(
                &raw mut (*pool).tx_desc.buf_ptr,
                (*pool).tx_buf.as_ptr() as u32,
            );
            write_volatile(&raw mut (*pool).tx_desc.next_ptr, 0);

            for i in 0..RX_RING_LEN {
                let next_i = (i + 1) % RX_RING_LEN;
                let buf_ptr = (*pool).rx_bufs[i].as_ptr() as u32;
                let next_desc_ptr = (&raw const (*pool).rx_descs[next_i]) as u32;
                let word0 = (DMA_BUF_SIZE as u32 & DESC_SIZE_MASK) | DESC_OWNER;
                write_volatile(&raw mut (*pool).rx_descs[i].buf_ptr, buf_ptr);
                write_volatile(&raw mut (*pool).rx_descs[i].next_ptr, next_desc_ptr);
                write_volatile(&raw mut (*pool).rx_descs[i].word0, word0);
            }
        }
        compiler_fence(Ordering::Release);

        let mac_lo = u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]);
        let mac_hi = u32::from(u16::from_le_bytes([mac[4], mac[5]]));
        wifi_write(REG_MAC_ADDR0_LOW, mac_lo);
        wifi_write(REG_MAC_ADDR0_HIGH, mac_hi);
        wifi_write(REG_CHANNEL, u32::from(channel));
        wifi_write(REG_RX_BASE, rx_head);
        wifi_write(REG_RX_NEXT, rx_head);
        wifi_write(REG_RX_LAST, 0);
        wifi_write(REG_RX_CTRL, RX_CTRL_ENABLE);

        Self {
            mac,
            rx_cursor: 0,
            seq_num: 1,
        }
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn next_seq(&mut self) -> u16 {
        let s = self.seq_num;
        self.seq_num = self.seq_num.wrapping_add(1) & 0x0FFF;
        s
    }

    /// Transmits a raw IEEE 802.11 frame via TX slot 0 DMA.
    pub fn tx_raw_80211(&mut self, frame: &[u8]) -> bool {
        if frame.is_empty() || frame.len() > DMA_BUF_SIZE {
            return false;
        }
        let pool = WIFI_DMA.get();
        let len = frame.len() as u32;
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), (*pool).tx_buf.as_mut_ptr(), frame.len());
            let word0 = (len & DESC_SIZE_MASK)
                | ((len & DESC_SIZE_MASK) << DESC_LEN_SHIFT)
                | DESC_EOF
                | DESC_OWNER;
            write_volatile(&raw mut (*pool).tx_desc.buf_ptr, (*pool).tx_buf.as_ptr() as u32);
            write_volatile(&raw mut (*pool).tx_desc.next_ptr, 0);
            write_volatile(&raw mut (*pool).tx_desc.word0, word0);
        }
        compiler_fence(Ordering::Release);

        wifi_write(REG_TX_DMA_COMPLETE, TX_START_TRIGGER);
        wifi_write(REG_TX_SLOT0_PLCP0, unsafe { &raw const (*pool).tx_desc } as u32);
        wifi_write(REG_TX_SLOT0_START, TX_START_TRIGGER);

        for _ in 0..1024 {
            if (wifi_read(REG_TX_DMA_COMPLETE) & TX_START_TRIGGER) != 0 {
                wifi_write(REG_TX_DMA_COMPLETE, TX_START_TRIGGER);
                wifi_write(REG_INT_CLR, INT_TX_COMPLETE);
                return true;
            }
        }
        wifi_write(REG_INT_CLR, INT_TX_COMPLETE);
        false
    }

    /// Checks the current RX DMA ring entry. When a frame is ready, returns the raw 802.11 bytes
    /// (with the 28-byte `wifi_pkt_rx_ctrl_t` prefix stripped). Caller must call `release_rx_desc()`
    /// once finished reading the returned slice.
    pub fn poll_rx_80211(&mut self) -> Option<&[u8]> {
        let pool = WIFI_DMA.get();
        loop {
            let idx = self.rx_cursor;
            let word0 = unsafe { read_volatile(&raw const (*pool).rx_descs[idx].word0) };
            if (word0 & DESC_OWNER) != 0 {
                return None;
            }
            compiler_fence(Ordering::Acquire);
            let total_len = ((word0 & DESC_LEN_MASK) >> DESC_LEN_SHIFT) as usize;
            if !(RX_PKT_CTRL_LEN..=DMA_BUF_SIZE).contains(&total_len) {
                self.release_rx_desc();
                continue;
            }
            let buf =
                unsafe { core::slice::from_raw_parts((*pool).rx_bufs[idx].as_ptr(), total_len) };
            let sig_len = (u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]])
                & DESC_SIZE_MASK) as usize;
            let max_frame = total_len - RX_PKT_CTRL_LEN;
            let frame_len = if sig_len > 0 && sig_len <= max_frame {
                sig_len
            } else {
                max_frame
            };
            wifi_write(REG_INT_CLR, INT_RX_COMPLETE);
            return Some(&buf[RX_PKT_CTRL_LEN..RX_PKT_CTRL_LEN + frame_len]);
        }
    }

    /// Re-arms the current RX descriptor for hardware DMA and advances the ring cursor.
    pub fn release_rx_desc(&mut self) {
        let pool = WIFI_DMA.get();
        let idx = self.rx_cursor;
        let word0 = (DMA_BUF_SIZE as u32 & DESC_SIZE_MASK) | DESC_OWNER;
        compiler_fence(Ordering::Release);
        unsafe {
            write_volatile(&raw mut (*pool).rx_descs[idx].word0, word0);
        }
        self.rx_cursor = (idx + 1) % RX_RING_LEN;
    }
}

// ---------------------------------------------------------------------------
// IEEE 802.11 management/data framing & LLC/SNAP <-> Ethernet II (zero-alloc)
// ---------------------------------------------------------------------------

pub const TYPE_MGMT: u8 = 0;
pub const TYPE_DATA: u8 = 2;

pub const SUBTYPE_ASSOC_REQ: u8 = 0;
pub const SUBTYPE_ASSOC_RESP: u8 = 1;
pub const SUBTYPE_PROBE_REQ: u8 = 4;
pub const SUBTYPE_PROBE_RESP: u8 = 5;
pub const SUBTYPE_BEACON: u8 = 8;
pub const SUBTYPE_AUTH: u8 = 11;
pub const SUBTYPE_DEAUTH: u8 = 12;

pub const SUBTYPE_DATA: u8 = 0;
pub const SUBTYPE_QOS_DATA: u8 = 8;

pub const ETH_HDR_LEN: usize = 14;
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const LLC_SNAP_HDR: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];
pub const BROADCAST_MAC: [u8; 6] = [0xFF; 6];

const SUPPORTED_RATES: [u8; 8] = [0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24];

#[derive(Clone, Copy)]
pub struct FrameHeader {
    pub frame_type: u8,
    pub subtype: u8,
    pub to_ds: bool,
    pub from_ds: bool,
    pub addr1: [u8; 6],
    pub addr2: [u8; 6],
    pub addr3: [u8; 6],
}

impl FrameHeader {
    pub fn parse(frame: &[u8]) -> Option<Self> {
        if frame.len() < 24 {
            return None;
        }
        let fc0 = frame[0];
        let fc1 = frame[1];
        Some(Self {
            frame_type: (fc0 >> 2) & 0x03,
            subtype: (fc0 >> 4) & 0x0F,
            to_ds: (fc1 & 0x01) != 0,
            from_ds: (fc1 & 0x02) != 0,
            addr1: read_mac(frame, 4)?,
            addr2: read_mac(frame, 10)?,
            addr3: read_mac(frame, 16)?,
        })
    }
}

pub enum MgmtFrame<'a> {
    Beacon {
        bssid: [u8; 6],
        ssid: &'a [u8],
        channel: Option<u8>,
    },
    ProbeReq {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        ssid: &'a [u8],
    },
    ProbeResp {
        bssid: [u8; 6],
        ssid: &'a [u8],
        channel: Option<u8>,
    },
    Auth {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        alg: u16,
        seq: u16,
        status: u16,
    },
    AssocReq {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        ssid: &'a [u8],
    },
    AssocResp {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        status: u16,
        aid: u16,
    },
    Deauth {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        reason: u16,
    },
}

#[derive(Clone, Copy)]
pub struct EthMeta {
    pub len: usize,
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub bssid: [u8; 6],
    pub to_ds: bool,
    pub from_ds: bool,
}

#[inline]
fn read_mac(buf: &[u8], off: usize) -> Option<[u8; 6]> {
    let s = buf.get(off..off + 6)?;
    let mut mac = [0u8; 6];
    mac.copy_from_slice(s);
    Some(mac)
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let s = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn push_bytes(out: &mut [u8], pos: &mut usize, data: &[u8]) -> Option<()> {
    let end = pos.checked_add(data.len())?;
    out.get_mut(*pos..end)?.copy_from_slice(data);
    *pos = end;
    Some(())
}

fn push_mgmt_hdr(
    out: &mut [u8],
    pos: &mut usize,
    subtype: u8,
    addr1: [u8; 6],
    addr2: [u8; 6],
    addr3: [u8; 6],
    seq_num: u16,
) -> Option<()> {
    let fc0 = (subtype << 4) | (TYPE_MGMT << 2);
    push_bytes(out, pos, &[fc0, 0x00, 0x00, 0x00])?;
    push_bytes(out, pos, &addr1)?;
    push_bytes(out, pos, &addr2)?;
    push_bytes(out, pos, &addr3)?;
    push_bytes(out, pos, &(seq_num << 4).to_le_bytes())
}

fn push_ie(out: &mut [u8], pos: &mut usize, id: u8, data: &[u8]) -> Option<()> {
    let len = data.len().min(u8::MAX as usize);
    push_bytes(out, pos, &[id, len as u8])?;
    push_bytes(out, pos, &data[..len])
}

fn parse_ies(ies: &[u8]) -> (&[u8], Option<u8>) {
    let mut ssid: &[u8] = &[];
    let mut channel = None;
    let mut pos = 0usize;
    while pos + 2 <= ies.len() {
        let id = ies[pos];
        let len = ies[pos + 1] as usize;
        pos += 2;
        let Some(val) = ies.get(pos..pos + len) else {
            break;
        };
        match id {
            0 => ssid = val,
            3 if !val.is_empty() => channel = Some(val[0]),
            _ => {}
        }
        pos += len;
    }
    (ssid, channel)
}

pub fn parse_mgmt_frame(frame: &[u8]) -> Option<MgmtFrame<'_>> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_MGMT {
        return None;
    }
    let body = frame.get(24..)?;
    match hdr.subtype {
        SUBTYPE_BEACON => {
            let (ssid, channel) = parse_ies(body.get(12..)?);
            Some(MgmtFrame::Beacon {
                bssid: hdr.addr3,
                ssid,
                channel,
            })
        }
        SUBTYPE_PROBE_REQ => {
            let (ssid, _) = parse_ies(body);
            Some(MgmtFrame::ProbeReq {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                ssid,
            })
        }
        SUBTYPE_PROBE_RESP => {
            let (ssid, channel) = parse_ies(body.get(12..)?);
            Some(MgmtFrame::ProbeResp {
                bssid: hdr.addr3,
                ssid,
                channel,
            })
        }
        SUBTYPE_AUTH => {
            let alg = read_u16_le(body, 0)?;
            let seq = read_u16_le(body, 2)?;
            let status = read_u16_le(body, 4)?;
            Some(MgmtFrame::Auth {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                alg,
                seq,
                status,
            })
        }
        SUBTYPE_ASSOC_REQ => {
            let (ssid, _) = parse_ies(body.get(4..)?);
            Some(MgmtFrame::AssocReq {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                ssid,
            })
        }
        SUBTYPE_ASSOC_RESP => {
            let status = read_u16_le(body, 2)?;
            let aid = read_u16_le(body, 4)? & 0x3FFF;
            Some(MgmtFrame::AssocResp {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                status,
                aid,
            })
        }
        SUBTYPE_DEAUTH => {
            let reason = read_u16_le(body, 0)?;
            Some(MgmtFrame::Deauth {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                reason,
            })
        }
        _ => None,
    }
}

pub fn build_beacon(
    out: &mut [u8],
    bssid: [u8; 6],
    timestamp_us: u64,
    channel: u8,
    ssid: &[u8],
    seq_num: u16,
) -> Option<usize> {
    let mut pos = 0;
    push_mgmt_hdr(
        out,
        &mut pos,
        SUBTYPE_BEACON,
        BROADCAST_MAC,
        bssid,
        bssid,
        seq_num,
    )?;
    push_bytes(out, &mut pos, &timestamp_us.to_le_bytes())?;
    push_bytes(out, &mut pos, &100u16.to_le_bytes())?;
    push_bytes(out, &mut pos, &0x0021u16.to_le_bytes())?;
    push_ie(out, &mut pos, 0, ssid)?;
    push_ie(out, &mut pos, 1, &SUPPORTED_RATES)?;
    push_ie(out, &mut pos, 3, &[channel])?;
    Some(pos)
}

pub fn build_probe_req(out: &mut [u8], src: [u8; 6], ssid: &[u8], seq_num: u16) -> Option<usize> {
    let mut pos = 0;
    push_mgmt_hdr(
        out,
        &mut pos,
        SUBTYPE_PROBE_REQ,
        BROADCAST_MAC,
        src,
        BROADCAST_MAC,
        seq_num,
    )?;
    push_ie(out, &mut pos, 0, ssid)?;
    push_ie(out, &mut pos, 1, &SUPPORTED_RATES)?;
    Some(pos)
}

pub fn build_probe_resp(
    out: &mut [u8],
    dst: [u8; 6],
    bssid: [u8; 6],
    timestamp_us: u64,
    channel: u8,
    ssid: &[u8],
    seq_num: u16,
) -> Option<usize> {
    let mut pos = 0;
    push_mgmt_hdr(out, &mut pos, SUBTYPE_PROBE_RESP, dst, bssid, bssid, seq_num)?;
    push_bytes(out, &mut pos, &timestamp_us.to_le_bytes())?;
    push_bytes(out, &mut pos, &100u16.to_le_bytes())?;
    push_bytes(out, &mut pos, &0x0021u16.to_le_bytes())?;
    push_ie(out, &mut pos, 0, ssid)?;
    push_ie(out, &mut pos, 1, &SUPPORTED_RATES)?;
    push_ie(out, &mut pos, 3, &[channel])?;
    Some(pos)
}

pub fn build_auth(
    out: &mut [u8],
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    seq: u16,
    status: u16,
    seq_num: u16,
) -> Option<usize> {
    let mut pos = 0;
    push_mgmt_hdr(out, &mut pos, SUBTYPE_AUTH, dst, src, bssid, seq_num)?;
    push_bytes(out, &mut pos, &0u16.to_le_bytes())?; // Open System
    push_bytes(out, &mut pos, &seq.to_le_bytes())?;
    push_bytes(out, &mut pos, &status.to_le_bytes())?;
    Some(pos)
}

pub fn build_assoc_req(
    out: &mut [u8],
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    ssid: &[u8],
    seq_num: u16,
) -> Option<usize> {
    let mut pos = 0;
    push_mgmt_hdr(out, &mut pos, SUBTYPE_ASSOC_REQ, dst, src, bssid, seq_num)?;
    push_bytes(out, &mut pos, &0x0021u16.to_le_bytes())?;
    push_bytes(out, &mut pos, &10u16.to_le_bytes())?;
    push_ie(out, &mut pos, 0, ssid)?;
    push_ie(out, &mut pos, 1, &SUPPORTED_RATES)?;
    Some(pos)
}

pub fn build_assoc_resp(
    out: &mut [u8],
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    status: u16,
    aid: u16,
    seq_num: u16,
) -> Option<usize> {
    let mut pos = 0;
    push_mgmt_hdr(out, &mut pos, SUBTYPE_ASSOC_RESP, dst, src, bssid, seq_num)?;
    push_bytes(out, &mut pos, &0x0021u16.to_le_bytes())?;
    push_bytes(out, &mut pos, &status.to_le_bytes())?;
    push_bytes(out, &mut pos, &(0xC000u16 | (aid & 0x3FFF)).to_le_bytes())?;
    push_ie(out, &mut pos, 1, &SUPPORTED_RATES)?;
    Some(pos)
}

/// Decodes an 802.11 Data or QoS Data frame (LLC/SNAP) into an Ethernet II frame in `out`.
pub fn data_to_ethernet(frame: &[u8], out: &mut [u8]) -> Option<EthMeta> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_DATA {
        return None;
    }
    let hdr_len = match hdr.subtype {
        SUBTYPE_DATA => 24,
        SUBTYPE_QOS_DATA => 26,
        _ => return None,
    };
    let (bssid, src_mac, dst_mac) = match (hdr.to_ds, hdr.from_ds) {
        (true, false) => (hdr.addr1, hdr.addr2, hdr.addr3),
        (false, true) => (hdr.addr2, hdr.addr3, hdr.addr1),
        _ => return None,
    };
    let payload = frame.get(hdr_len..)?;
    if payload.len() < 8 || payload[..6] != LLC_SNAP_HDR {
        return None;
    }
    let ethertype = &payload[6..8];
    let body = &payload[8..];
    let mut pos = 0;
    push_bytes(out, &mut pos, &dst_mac)?;
    push_bytes(out, &mut pos, &src_mac)?;
    push_bytes(out, &mut pos, ethertype)?;
    push_bytes(out, &mut pos, body)?;
    Some(EthMeta {
        len: pos,
        src_mac,
        dst_mac,
        bssid,
        to_ds: hdr.to_ds,
        from_ds: hdr.from_ds,
    })
}

/// Encapsulates an Ethernet II frame into an 802.11 ToDS Data frame (STA -> AP).
pub fn ethernet_to_to_ds(
    eth: &[u8],
    bssid: [u8; 6],
    seq_num: u16,
    out: &mut [u8],
) -> Option<usize> {
    let dst = read_mac(eth, 0)?;
    let src = read_mac(eth, 6)?;
    let ethertype = eth.get(12..14)?;
    let body = eth.get(14..)?;
    let mut pos = 0;
    push_bytes(
        out,
        &mut pos,
        &[(SUBTYPE_DATA << 4) | (TYPE_DATA << 2), 0x01, 0x00, 0x00],
    )?;
    push_bytes(out, &mut pos, &bssid)?;
    push_bytes(out, &mut pos, &src)?;
    push_bytes(out, &mut pos, &dst)?;
    push_bytes(out, &mut pos, &(seq_num << 4).to_le_bytes())?;
    push_bytes(out, &mut pos, &LLC_SNAP_HDR)?;
    push_bytes(out, &mut pos, ethertype)?;
    push_bytes(out, &mut pos, body)?;
    Some(pos)
}

/// Encapsulates an Ethernet II frame into an 802.11 FromDS Data frame (AP -> STA).
pub fn ethernet_to_from_ds(
    eth: &[u8],
    bssid: [u8; 6],
    seq_num: u16,
    out: &mut [u8],
) -> Option<usize> {
    let dst = read_mac(eth, 0)?;
    let src = read_mac(eth, 6)?;
    let ethertype = eth.get(12..14)?;
    let body = eth.get(14..)?;
    let mut pos = 0;
    push_bytes(
        out,
        &mut pos,
        &[(SUBTYPE_DATA << 4) | (TYPE_DATA << 2), 0x02, 0x00, 0x00],
    )?;
    push_bytes(out, &mut pos, &dst)?;
    push_bytes(out, &mut pos, &bssid)?;
    push_bytes(out, &mut pos, &src)?;
    push_bytes(out, &mut pos, &(seq_num << 4).to_le_bytes())?;
    push_bytes(out, &mut pos, &LLC_SNAP_HDR)?;
    push_bytes(out, &mut pos, ethertype)?;
    push_bytes(out, &mut pos, body)?;
    Some(pos)
}

/// RFC 1071 one's-complement Internet checksum.
pub fn inet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// IPv4/UDP checksum over pseudo-header + UDP header/payload.
pub fn udp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], udp_segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    sum += u32::from(u16::from_be_bytes([src_ip[0], src_ip[1]]));
    sum += u32::from(u16::from_be_bytes([src_ip[2], src_ip[3]]));
    sum += u32::from(u16::from_be_bytes([dst_ip[0], dst_ip[1]]));
    sum += u32::from(u16::from_be_bytes([dst_ip[2], dst_ip[3]]));
    sum += 17; // UDP
    sum += udp_segment.len() as u32;

    let mut i = 0;
    while i + 1 < udp_segment.len() {
        sum += u32::from(u16::from_be_bytes([udp_segment[i], udp_segment[i + 1]]));
        i += 2;
    }
    if i < udp_segment.len() {
        sum += u32::from(udp_segment[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let c = !(sum as u16);
    if c == 0 { 0xFFFF } else { c }
}

/// Builds an Ethernet II + IPv4 + UDP frame with valid checksums into `out`.
#[allow(clippy::too_many_arguments)]
pub fn build_eth_ipv4_udp(
    out: &mut [u8],
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Option<usize> {
    let udp_len = (8usize.checked_add(payload.len())?) as u16;
    let total_len = 20u16.checked_add(udp_len)?;
    let mut pos = 0;

    push_bytes(out, &mut pos, &dst_mac)?;
    push_bytes(out, &mut pos, &src_mac)?;
    push_bytes(out, &mut pos, &ETHERTYPE_IPV4.to_be_bytes())?;

    let ip_start = pos;
    push_bytes(out, &mut pos, &[0x45, 0x00])?;
    push_bytes(out, &mut pos, &total_len.to_be_bytes())?;
    push_bytes(out, &mut pos, &0u16.to_be_bytes())?;
    push_bytes(out, &mut pos, &0x4000u16.to_be_bytes())?;
    push_bytes(out, &mut pos, &[64, 17, 0, 0])?;
    push_bytes(out, &mut pos, &src_ip)?;
    push_bytes(out, &mut pos, &dst_ip)?;
    let ip_cksum = inet_checksum(&out[ip_start..ip_start + 20]);
    out[ip_start + 10..ip_start + 12].copy_from_slice(&ip_cksum.to_be_bytes());

    let udp_start = pos;
    push_bytes(out, &mut pos, &src_port.to_be_bytes())?;
    push_bytes(out, &mut pos, &dst_port.to_be_bytes())?;
    push_bytes(out, &mut pos, &udp_len.to_be_bytes())?;
    push_bytes(out, &mut pos, &0u16.to_be_bytes())?;
    push_bytes(out, &mut pos, payload)?;
    let u_cksum = udp_checksum(src_ip, dst_ip, &out[udp_start..pos]);
    out[udp_start + 6..udp_start + 8].copy_from_slice(&u_cksum.to_be_bytes());
    Some(pos)
}

// ---------------------------------------------------------------------------
// Static RX Ethernet queue & smoltcp Device adapter
// ---------------------------------------------------------------------------

pub struct RxFrameQueue {
    frames: [[u8; MAX_ETH_LEN]; RX_QUEUE_DEPTH],
    lens: [usize; RX_QUEUE_DEPTH],
    head: usize,
    tail: usize,
    count: usize,
}

impl RxFrameQueue {
    pub const fn new() -> Self {
        Self {
            frames: [[0u8; MAX_ETH_LEN]; RX_QUEUE_DEPTH],
            lens: [0; RX_QUEUE_DEPTH],
            head: 0,
            tail: 0,
            count: 0,
        }
    }

    pub fn push(&mut self, eth: &[u8]) -> bool {
        if self.count >= RX_QUEUE_DEPTH || eth.len() > MAX_ETH_LEN {
            return false;
        }
        self.frames[self.tail][..eth.len()].copy_from_slice(eth);
        self.lens[self.tail] = eth.len();
        self.tail = (self.tail + 1) % RX_QUEUE_DEPTH;
        self.count += 1;
        true
    }

    pub fn pop_into(&mut self, dst: &mut [u8; MAX_ETH_LEN]) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let len = self.lens[self.head];
        dst[..len].copy_from_slice(&self.frames[self.head][..len]);
        self.head = (self.head + 1) % RX_QUEUE_DEPTH;
        self.count -= 1;
        Some(len)
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

pub struct NetScratch {
    pub rx_queue: RxFrameQueue,
    pub rx_active_buf: [u8; MAX_ETH_LEN],
    pub tx_eth_buf: [u8; MAX_ETH_LEN],
    pub tx_80211_buf: [u8; DMA_BUF_SIZE],
    pub mgmt_tx_buf: [u8; 256],
    pub eth_decode_buf: [u8; MAX_ETH_LEN],
}

impl NetScratch {
    pub const fn new() -> Self {
        Self {
            rx_queue: RxFrameQueue::new(),
            rx_active_buf: [0u8; MAX_ETH_LEN],
            tx_eth_buf: [0u8; MAX_ETH_LEN],
            tx_80211_buf: [0u8; DMA_BUF_SIZE],
            mgmt_tx_buf: [0u8; 256],
            eth_decode_buf: [0u8; MAX_ETH_LEN],
        }
    }
}

pub struct WifiEthDevice<'a> {
    pub mac: &'a mut WifiMac,
    pub rx_queue: &'a mut RxFrameQueue,
    pub bssid: [u8; 6],
    pub to_ds: bool,
    pub rx_active_buf: &'a mut [u8; MAX_ETH_LEN],
    pub tx_eth_buf: &'a mut [u8; MAX_ETH_LEN],
    pub tx_80211_buf: &'a mut [u8; DMA_BUF_SIZE],
}

pub struct WifiRxToken<'a> {
    frame: &'a [u8],
}

pub struct WifiTxToken<'a> {
    mac: &'a mut WifiMac,
    bssid: [u8; 6],
    to_ds: bool,
    tx_eth_buf: &'a mut [u8; MAX_ETH_LEN],
    tx_80211_buf: &'a mut [u8; DMA_BUF_SIZE],
}

impl RxToken for WifiRxToken<'_> {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(self.frame)
    }
}

impl TxToken for WifiTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let bounded = len.min(self.tx_eth_buf.len());
        let buf = &mut self.tx_eth_buf[..bounded];
        let result = f(buf);
        let seq = self.mac.next_seq();
        let encoded = if self.to_ds {
            ethernet_to_to_ds(buf, self.bssid, seq, self.tx_80211_buf)
        } else {
            ethernet_to_from_ds(buf, self.bssid, seq, self.tx_80211_buf)
        };
        if let Some(frame_len) = encoded {
            let _ = self.mac.tx_raw_80211(&self.tx_80211_buf[..frame_len]);
        }
        result
    }
}

impl Device for WifiEthDevice<'_> {
    type RxToken<'a>
        = WifiRxToken<'a>
    where
        Self: 'a;
    type TxToken<'a>
        = WifiTxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let len = self.rx_queue.pop_into(self.rx_active_buf)?;
        Some((
            WifiRxToken {
                frame: &self.rx_active_buf[..len],
            },
            WifiTxToken {
                mac: &mut *self.mac,
                bssid: self.bssid,
                to_ds: self.to_ds,
                tx_eth_buf: &mut *self.tx_eth_buf,
                tx_80211_buf: &mut *self.tx_80211_buf,
            },
        ))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(WifiTxToken {
            mac: &mut *self.mac,
            bssid: self.bssid,
            to_ds: self.to_ds,
            tx_eth_buf: &mut *self.tx_eth_buf,
            tx_80211_buf: &mut *self.tx_80211_buf,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = ETH_MTU_WITH_HDR;
        caps.max_burst_size = Some(4);
        caps
    }
}
