//! STM32F4 `USB_OTG_FS` (Synopsys DWC2) device-mode controller with built-in virtual USB CDC-ACM host.
//!
//! Reference: RM0090 Chapter 34 (USB on-the-go full-speed, `OTG_FS` at `0x5000_0000`, size `0x40000`).
//!
//! Exposes a standard `UartDevice` stream over the emulated USB CDC-ACM bulk IN/OUT endpoints so
//! unmodified USB-VCP firmwares (such as MicroPython STM32F4DISC / PYBV11 and Betaflight VCP)
//! enumerate, assert DTR/RTS, and exchange console RX/TX bytes seamlessly.

use std::collections::VecDeque;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext, UartDevice, us_to_ps};

use crate::{extract_read, merge_write};

const NUM_EPS: usize = 6;

// Global core registers (0x000..0x1FF)
const REG_GOTGCTL: u64 = 0x000;
const REG_GOTGINT: u64 = 0x004;
const REG_GAHBCFG: u64 = 0x008;
const REG_GUSBCFG: u64 = 0x00C;
const REG_GRSTCTL: u64 = 0x010;
const REG_GINTSTS: u64 = 0x014;
const REG_GINTMSK: u64 = 0x018;
const REG_GRXSTSR: u64 = 0x01C;
const REG_GRXSTSP: u64 = 0x020;
const REG_GRXFSIZ: u64 = 0x024;
const REG_DIEPTXF0: u64 = 0x028;
const REG_GCCFG: u64 = 0x038;
const REG_CID: u64 = 0x03C;

// Device mode registers (0x800..0xBFF)
const REG_DCFG: u64 = 0x800;
const REG_DCTL: u64 = 0x804;
const REG_DSTS: u64 = 0x808;
const REG_DIEPMSK: u64 = 0x810;
const REG_DOEPMSK: u64 = 0x814;
const REG_DAINT: u64 = 0x818;
const REG_DAINTMSK: u64 = 0x81C;
const REG_DIEPEMPMSK: u64 = 0x834;

// Power & clock gating
const REG_PCGCCTL: u64 = 0xE00;

// GINTSTS bits
const GINT_SOF: u32 = 1 << 3;
const GINT_RXFLVL: u32 = 1 << 4;
const GINT_USBRST: u32 = 1 << 12;
const GINT_ENUMDNE: u32 = 1 << 13;
const GINT_IEPINT: u32 = 1 << 18;
const GINT_OEPINT: u32 = 1 << 19;

// DIEPINT / DOEPINT bits
const EPINT_XFRC: u32 = 1 << 0;
const EPINT_STUP: u32 = 1 << 3;
const EPINT_TXFE: u32 = 1 << 7;

// DIEPCTL / DOEPCTL bits
const EPCTL_USBAEP: u32 = 1 << 15;
const EPCTL_NAKSTS: u32 = 1 << 17;
const EPCTL_CNAK: u32 = 1 << 26;
const EPCTL_SNAK: u32 = 1 << 27;
const EPCTL_EPDIS: u32 = 1 << 30;
const EPCTL_EPENA: u32 = 1 << 31;

// GRXSTSP PKTSTS values
const PKTSTS_OUT_DATA: u32 = 0b0010;
const PKTSTS_SETUP_DATA: u32 = 0b0110;

// Scheduler event tags
const TAG_HOST_STEP: u32 = 1;
const TAG_RX_POLL: u32 = 2;

#[derive(Debug, Clone)]
struct RxPacket {
    ep: u8,
    pktsts: u32,
    data: Vec<u8>,
}

#[derive(Debug, Default, Clone)]
struct InEndpoint {
    ctl: u32,
    int: u32,
    tsiz: u32,
    tx_remaining: usize,
    tx_buf: Vec<u8>,
}

#[derive(Debug, Default, Clone)]
struct OutEndpoint {
    ctl: u32,
    int: u32,
    tsiz: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostStage {
    Idle,
    SendReset,
    SendEnumDone,
    GetDevDesc,
    GetDevDescStatus,
    SetAddress,
    GetCfgDescShort,
    GetCfgDescShortStatus,
    GetCfgDescFull,
    GetCfgDescFullStatus,
    SetConfiguration,
    SetLineCoding,
    SetLineCodingData,
    SetControlLineState,
    Configured,
}

/// STM32F4 `USB_OTG_FS` (DWC2) peripheral with an embedded virtual USB CDC-ACM host.
pub struct Stm32OtgFs {
    name: String,
    irq: Option<u32>,
    uart: Option<Box<dyn UartDevice>>,

    // Global registers
    gotgctl: u32,
    gotgint: u32,
    gahbcfg: u32,
    gusbcfg: u32,
    gintsts: u32,
    gintmsk: u32,
    grxfsiz: u32,
    dieptxf0: u32,
    dieptxf: [u32; 5],
    gccfg: u32,

    // Device registers
    dcfg: u32,
    dctl: u32,
    diepmsk: u32,
    doepmsk: u32,
    daintmsk: u32,
    diepempmsk: u32,
    pcgcctl: u32,

    in_eps: [InEndpoint; NUM_EPS],
    out_eps: [OutEndpoint; NUM_EPS],

    // RX FIFO state
    rx_queue: VecDeque<RxPacket>,
    rx_active: Option<(u8, u32, Vec<u8>, usize)>,

    // Virtual USB CDC-ACM host state
    host_stage: HostStage,
    host_scheduled: bool,
    rx_poll_scheduled: bool,
    ep0_in_acc: Vec<u8>,
    ep0_expected_in: usize,
    cfg_total_len: usize,
    cdc_ctrl_iface: u8,
    cdc_in_ep: u8,
    cdc_out_ep: u8,
    pending_host_rx: VecDeque<u8>,
}

impl Stm32OtgFs {
    /// Creates a new STM32F4 `USB_OTG_FS` peripheral with an optional virtual serial backend.
    pub fn new(
        name: impl Into<String>,
        irq: Option<u32>,
        uart: Option<Box<dyn UartDevice>>,
    ) -> Self {
        let mut dev = Self {
            name: name.into(),
            irq,
            uart,
            gotgctl: 0x0009_0000, // BSVLD=1, CIDSTS=1
            gotgint: 0,
            gahbcfg: 0,
            gusbcfg: 0x0000_1400,
            gintsts: 0,
            gintmsk: 0,
            grxfsiz: 0x0000_0200,
            dieptxf0: 0x0020_0200,
            dieptxf: [0x0020_0220; 5],
            gccfg: 0,
            dcfg: 0x0220_0000,
            dctl: 0x0000_0002, // SDIS=1 on reset
            diepmsk: 0,
            doepmsk: 0,
            daintmsk: 0,
            diepempmsk: 0,
            pcgcctl: 0,
            in_eps: std::array::from_fn(|_| InEndpoint::default()),
            out_eps: std::array::from_fn(|_| OutEndpoint::default()),
            rx_queue: VecDeque::new(),
            rx_active: None,
            host_stage: HostStage::Idle,
            host_scheduled: false,
            rx_poll_scheduled: false,
            ep0_in_acc: Vec::new(),
            ep0_expected_in: 0,
            cfg_total_len: 9,
            cdc_ctrl_iface: 0,
            cdc_in_ep: 1,
            cdc_out_ep: 1,
            pending_host_rx: VecDeque::new(),
        };
        dev.in_eps[0].ctl = EPCTL_USBAEP;
        dev.out_eps[0].ctl = EPCTL_USBAEP;
        dev
    }

    fn reset_core_regs(&mut self) {
        self.gotgctl = 0x0009_0000;
        self.gotgint = 0;
        self.gintsts = 0;
        self.rx_queue.clear();
        self.rx_active = None;
        for ep in &mut self.in_eps {
            *ep = InEndpoint::default();
        }
        for ep in &mut self.out_eps {
            *ep = OutEndpoint::default();
        }
        self.in_eps[0].ctl = EPCTL_USBAEP;
        self.out_eps[0].ctl = EPCTL_USBAEP;
        self.host_stage = HostStage::Idle;
        self.host_scheduled = false;
        self.ep0_in_acc.clear();
        self.ep0_expected_in = 0;
    }

    fn daint_word(&self) -> u32 {
        let mut daint = 0u32;
        for i in 0..NUM_EPS {
            let in_masked = (self.in_eps[i].int & self.diepmsk) != 0
                || (((self.diepempmsk >> i) & 1) != 0 && (self.in_eps[i].ctl & EPCTL_EPENA) != 0);
            if in_masked {
                daint |= 1u32 << i;
            }
            if (self.out_eps[i].int & self.doepmsk) != 0 {
                daint |= 1u32 << (16 + i);
            }
        }
        daint
    }

    fn live_gintsts(&self) -> u32 {
        let mut sts = self.gintsts & !(GINT_RXFLVL | GINT_IEPINT | GINT_OEPINT);
        if !self.rx_queue.is_empty() {
            sts |= GINT_RXFLVL;
        }
        let daint = self.daint_word() & self.daintmsk;
        if (daint & 0xFFFF) != 0 {
            sts |= GINT_IEPINT;
        }
        if (daint >> 16) != 0 {
            sts |= GINT_OEPINT;
        }
        sts
    }

    fn sync_irq(&self, ctx: &mut SimContext<'_>) {
        if let Some(irq) = self.irq {
            let global_en = (self.gahbcfg & 1) != 0;
            let active = global_en && (self.live_gintsts() & self.gintmsk) != 0;
            if active {
                ctx.raise_irq(irq);
            } else {
                ctx.lower_irq(irq);
            }
        }
    }

    fn schedule_host_step(&mut self, ctx: &mut SimContext<'_>, delay_us: u64) {
        if !self.host_scheduled {
            self.host_scheduled = true;
            ctx.schedule_after(us_to_ps(delay_us), TAG_HOST_STEP);
        }
    }

    fn maybe_start_enumeration(&mut self, ctx: &mut SimContext<'_>) {
        let connected = (self.dctl & (1 << 1)) == 0; // SDIS == 0
        let irq_ready = (self.gahbcfg & 1) != 0 && self.gintmsk != 0;
        if self.host_stage == HostStage::Idle && connected && irq_ready {
            self.host_stage = HostStage::SendReset;
            self.schedule_host_step(ctx, 1_000);
        }
    }

    fn enqueue_setup(&mut self, setup: [u8; 8], ctx: &mut SimContext<'_>) {
        self.rx_queue.push_back(RxPacket {
            ep: 0,
            pktsts: PKTSTS_SETUP_DATA,
            data: setup.to_vec(),
        });
        self.sync_irq(ctx);
    }

    fn enqueue_out_data(&mut self, ep: u8, data: Vec<u8>, ctx: &mut SimContext<'_>) {
        if data.is_empty() {
            // Zero-length OUT packet (e.g. control status OUT stage): directly complete OUT XFRC.
            let idx = usize::from(ep);
            if idx < NUM_EPS {
                self.out_eps[idx].ctl &= !EPCTL_EPENA;
                self.out_eps[idx].tsiz = 0;
                self.out_eps[idx].int |= EPINT_XFRC;
            }
            self.sync_irq(ctx);
            return;
        }
        self.rx_queue.push_back(RxPacket {
            ep,
            pktsts: PKTSTS_OUT_DATA,
            data,
        });
        self.sync_irq(ctx);
    }

    fn parse_config_descriptor(&mut self, desc: &[u8]) {
        let mut i = 0usize;
        let mut cur_iface_class = 0u8;
        while i + 2 <= desc.len() {
            let len = desc[i] as usize;
            let dtype = desc[i + 1];
            if len < 2 || i + len > desc.len() {
                break;
            }
            if dtype == 4 && len >= 9 {
                // Interface descriptor
                let cur_iface_num = desc[i + 2];
                cur_iface_class = desc[i + 5];
                if cur_iface_class == 0x02 {
                    // Communications Interface Class (CDC Control)
                    self.cdc_ctrl_iface = cur_iface_num;
                }
            } else if dtype == 5 && len >= 7 {
                // Endpoint descriptor
                let ep_addr = desc[i + 2];
                let attrs = desc[i + 3] & 0x03;
                let ep_num = ep_addr & 0x0F;
                if cur_iface_class == 0x0A && attrs == 2 && (1..NUM_EPS as u8).contains(&ep_num) {
                    // CDC Data Bulk endpoint
                    if (ep_addr & 0x80) != 0 {
                        self.cdc_in_ep = ep_num;
                    } else {
                        self.cdc_out_ep = ep_num;
                    }
                }
            }
            i += len;
        }
    }

    fn is_out_ep_armed(&self, ep: usize) -> bool {
        if ep >= NUM_EPS {
            return false;
        }
        let ctl = self.out_eps[ep].ctl;
        (ctl & EPCTL_EPENA) != 0 && (ctl & EPCTL_NAKSTS) == 0
    }

    fn try_deliver_cdc_rx(&mut self, ctx: &mut SimContext<'_>) {
        if self.host_stage != HostStage::Configured {
            return;
        }
        if let Some(uart) = self.uart.as_deref_mut() {
            while let Some(b) = uart.poll_rx() {
                self.pending_host_rx.push_back(b);
            }
        }
        let ep = usize::from(self.cdc_out_ep);
        if self.pending_host_rx.is_empty()
            || !self.is_out_ep_armed(ep)
            || !self.rx_queue.is_empty()
            || self.rx_active.is_some()
        {
            return;
        }
        let max_len = (self.out_eps[ep].tsiz & 0x7FFFF) as usize;
        let chunk_len = self.pending_host_rx.len().min(64).min(max_len.max(1));
        let mut chunk = Vec::with_capacity(chunk_len);
        for _ in 0..chunk_len {
            if let Some(b) = self.pending_host_rx.pop_front() {
                chunk.push(b);
            }
        }
        self.enqueue_out_data(self.cdc_out_ep, chunk, ctx);
    }

    fn on_ep_in_complete(&mut self, ep: usize, data: Vec<u8>, ctx: &mut SimContext<'_>) {
        if ep == 0 {
            match self.host_stage {
                HostStage::GetDevDesc => {
                    self.ep0_in_acc.extend_from_slice(&data);
                    if self.ep0_in_acc.len() >= self.ep0_expected_in || data.len() < 64 {
                        self.host_stage = HostStage::GetDevDescStatus;
                        self.schedule_host_step(ctx, 200);
                    }
                }
                HostStage::SetAddress => {
                    self.host_stage = HostStage::GetCfgDescShort;
                    self.schedule_host_step(ctx, 200);
                }
                HostStage::GetCfgDescShort => {
                    self.ep0_in_acc.extend_from_slice(&data);
                    if self.ep0_in_acc.len() >= 4 {
                        self.cfg_total_len =
                            u16::from_le_bytes([self.ep0_in_acc[2], self.ep0_in_acc[3]]) as usize;
                    }
                    if self.ep0_in_acc.len() >= self.ep0_expected_in || data.len() < 64 {
                        self.host_stage = HostStage::GetCfgDescShortStatus;
                        self.schedule_host_step(ctx, 200);
                    }
                }
                HostStage::GetCfgDescFull => {
                    self.ep0_in_acc.extend_from_slice(&data);
                    if self.ep0_in_acc.len() >= self.ep0_expected_in || data.len() < 64 {
                        let desc = std::mem::take(&mut self.ep0_in_acc);
                        self.parse_config_descriptor(&desc);
                        self.host_stage = HostStage::GetCfgDescFullStatus;
                        self.schedule_host_step(ctx, 200);
                    }
                }
                HostStage::SetConfiguration => {
                    self.host_stage = HostStage::SetLineCoding;
                    self.schedule_host_step(ctx, 200);
                }
                HostStage::SetLineCodingData => {
                    self.host_stage = HostStage::SetControlLineState;
                    self.schedule_host_step(ctx, 200);
                }
                HostStage::SetControlLineState => {
                    self.host_stage = HostStage::Configured;
                    if !self.rx_poll_scheduled {
                        self.rx_poll_scheduled = true;
                        ctx.schedule_after(us_to_ps(2_000), TAG_RX_POLL);
                    }
                    self.try_deliver_cdc_rx(ctx);
                }
                _ => {}
            }
        } else if ep == usize::from(self.cdc_in_ep)
            && let Some(uart) = self.uart.as_deref_mut()
        {
            for b in data {
                uart.on_tx(b);
            }
        }
    }

    fn advance_host(&mut self, ctx: &mut SimContext<'_>) {
        self.host_scheduled = false;
        match self.host_stage {
            HostStage::Idle | HostStage::Configured => {}
            HostStage::SendReset => {
                self.gintsts |= GINT_USBRST;
                self.host_stage = HostStage::SendEnumDone;
                self.schedule_host_step(ctx, 1_000);
                self.sync_irq(ctx);
            }
            HostStage::SendEnumDone => {
                self.gintsts |= GINT_ENUMDNE;
                self.host_stage = HostStage::GetDevDesc;
                self.schedule_host_step(ctx, 1_000);
                self.sync_irq(ctx);
            }
            HostStage::GetDevDesc => {
                self.ep0_in_acc.clear();
                self.ep0_expected_in = 18;
                // GET_DESCRIPTOR (Device, len=18)
                self.enqueue_setup([0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00], ctx);
            }
            HostStage::GetDevDescStatus => {
                self.enqueue_out_data(0, Vec::new(), ctx);
                self.host_stage = HostStage::SetAddress;
                self.schedule_host_step(ctx, 200);
            }
            HostStage::SetAddress => {
                // SET_ADDRESS (addr=1)
                self.enqueue_setup([0x00, 0x05, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00], ctx);
            }
            HostStage::GetCfgDescShort => {
                self.ep0_in_acc.clear();
                self.ep0_expected_in = 9;
                // GET_DESCRIPTOR (Configuration, len=9)
                self.enqueue_setup([0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 0x09, 0x00], ctx);
            }
            HostStage::GetCfgDescShortStatus => {
                self.enqueue_out_data(0, Vec::new(), ctx);
                self.host_stage = HostStage::GetCfgDescFull;
                self.schedule_host_step(ctx, 200);
            }
            HostStage::GetCfgDescFull => {
                self.ep0_in_acc.clear();
                let len = self.cfg_total_len.clamp(9, 255) as u16;
                self.ep0_expected_in = len as usize;
                let [lo, hi] = len.to_le_bytes();
                self.enqueue_setup([0x80, 0x06, 0x00, 0x02, 0x00, 0x00, lo, hi], ctx);
            }
            HostStage::GetCfgDescFullStatus => {
                self.enqueue_out_data(0, Vec::new(), ctx);
                self.host_stage = HostStage::SetConfiguration;
                self.schedule_host_step(ctx, 200);
            }
            HostStage::SetConfiguration => {
                // SET_CONFIGURATION (cfg=1)
                self.enqueue_setup([0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00], ctx);
            }
            HostStage::SetLineCoding => {
                // CDC SET_LINE_CODING (7 bytes OUT on ctrl_iface)
                self.host_stage = HostStage::SetLineCodingData;
                self.enqueue_setup(
                    [
                        0x21,
                        0x20,
                        0x00,
                        0x00,
                        self.cdc_ctrl_iface,
                        0x00,
                        0x07,
                        0x00,
                    ],
                    ctx,
                );
                self.schedule_host_step(ctx, 200);
            }
            HostStage::SetLineCodingData => {
                // 115200 bps, 1 stop bit, no parity, 8 data bits
                self.enqueue_out_data(0, vec![0x00, 0xC2, 0x01, 0x00, 0x00, 0x00, 0x08], ctx);
            }
            HostStage::SetControlLineState => {
                // CDC SET_CONTROL_LINE_STATE (DTR=1 | RTS=1 = 0x0003)
                self.enqueue_setup(
                    [
                        0x21,
                        0x22,
                        0x03,
                        0x00,
                        self.cdc_ctrl_iface,
                        0x00,
                        0x00,
                        0x00,
                    ],
                    ctx,
                );
            }
        }
    }

    fn finish_rx_packet(&mut self, ep: u8, pktsts: u32, len: usize, ctx: &mut SimContext<'_>) {
        let idx = usize::from(ep);
        if idx < NUM_EPS {
            if pktsts == PKTSTS_SETUP_DATA {
                self.out_eps[idx].int |= EPINT_STUP;
            } else if pktsts == PKTSTS_OUT_DATA {
                self.out_eps[idx].ctl &= !EPCTL_EPENA;
                let cur_sz = self.out_eps[idx].tsiz & 0x7FFFF;
                let rem = cur_sz.saturating_sub(len as u32);
                self.out_eps[idx].tsiz = (self.out_eps[idx].tsiz & !0x7FFFF) | rem;
                self.out_eps[idx].int |= EPINT_XFRC;
            }
        }
        self.sync_irq(ctx);
    }

    fn pop_rx_fifo_word(&mut self, ctx: &mut SimContext<'_>) -> u32 {
        let Some((ep, pktsts, data, mut pos)) = self.rx_active.take() else {
            return 0;
        };
        let mut word_bytes = [0u8; 4];
        for slot in &mut word_bytes {
            if pos < data.len() {
                *slot = data[pos];
                pos += 1;
            }
        }
        let word = u32::from_le_bytes(word_bytes);
        if pos >= data.len() {
            let len = data.len();
            self.finish_rx_packet(ep, pktsts, len, ctx);
        } else {
            self.rx_active = Some((ep, pktsts, data, pos));
        }
        word
    }

    fn push_tx_fifo_word(&mut self, ep: usize, value: u32, ctx: &mut SimContext<'_>) {
        if ep >= NUM_EPS {
            return;
        }
        let bytes = value.to_le_bytes();
        let take = self.in_eps[ep].tx_remaining.min(4);
        if take == 0 {
            return;
        }
        self.in_eps[ep].tx_buf.extend_from_slice(&bytes[..take]);
        self.in_eps[ep].tx_remaining -= take;
        if self.in_eps[ep].tx_remaining == 0 {
            self.in_eps[ep].ctl &= !EPCTL_EPENA;
            self.in_eps[ep].tsiz = 0;
            self.in_eps[ep].int |= EPINT_XFRC;
            let payload = std::mem::take(&mut self.in_eps[ep].tx_buf);
            self.on_ep_in_complete(ep, payload, ctx);
            self.sync_irq(ctx);
        }
    }
}

impl MmioPeripheral for Stm32OtgFs {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        // Data FIFO window: 0x1000..0x3FFFF
        if offset >= 0x1000 {
            let word = self.pop_rx_fifo_word(ctx);
            return extract_read(word, offset, width);
        }

        let reg = offset & !3;
        let word = match reg {
            REG_GOTGCTL => self.gotgctl,
            REG_GOTGINT => self.gotgint,
            REG_GAHBCFG => self.gahbcfg,
            REG_GUSBCFG => self.gusbcfg,
            REG_GRSTCTL => 1 << 31, // AHBIDL = 1, all reset/flush bits clear
            REG_GINTSTS => self.live_gintsts(),
            REG_GINTMSK => self.gintmsk,
            REG_GRXSTSR => self
                .rx_queue
                .front()
                .map(|p| {
                    u32::from(p.ep & 0xF)
                        | (((p.data.len() as u32) & 0x7FF) << 4)
                        | ((p.pktsts & 0xF) << 17)
                })
                .unwrap_or(0),
            REG_GRXSTSP => {
                if let Some(pkt) = self.rx_queue.pop_front() {
                    let word = u32::from(pkt.ep & 0xF)
                        | (((pkt.data.len() as u32) & 0x7FF) << 4)
                        | ((pkt.pktsts & 0xF) << 17);
                    if pkt.data.is_empty() {
                        self.finish_rx_packet(pkt.ep, pkt.pktsts, 0, ctx);
                    } else {
                        self.rx_active = Some((pkt.ep, pkt.pktsts, pkt.data, 0));
                    }
                    self.sync_irq(ctx);
                    word
                } else {
                    0
                }
            }
            REG_GRXFSIZ => self.grxfsiz,
            REG_DIEPTXF0 => self.dieptxf0,
            0x104..=0x114 => {
                let idx = ((reg - 0x104) / 4) as usize;
                self.dieptxf.get(idx).copied().unwrap_or(0)
            }
            REG_GCCFG => self.gccfg,
            REG_CID => 0x0000_1200,
            REG_DCFG => self.dcfg,
            REG_DCTL => self.dctl,
            REG_DSTS => {
                // ENUMSPD = 0b11 (Full Speed), FNSOF = frame counter (1 ms ticks)
                let frame = ((ctx.now_ps() / 1_000_000_000) & 0x3FFF) as u32;
                (0b11 << 1) | (frame << 8)
            }
            REG_DIEPMSK => self.diepmsk,
            REG_DOEPMSK => self.doepmsk,
            REG_DAINT => self.daint_word(),
            REG_DAINTMSK => self.daintmsk,
            REG_DIEPEMPMSK => self.diepempmsk,
            REG_PCGCCTL => self.pcgcctl,
            0x900..=0x9BF => {
                let ep = ((reg - 0x900) / 0x20) as usize;
                let sub = (reg - 0x900) % 0x20;
                if ep < NUM_EPS {
                    match sub {
                        0x00 => self.in_eps[ep].ctl,
                        0x08 => self.in_eps[ep].int | EPINT_TXFE,
                        0x10 => self.in_eps[ep].tsiz,
                        0x18 => 0x0080, // 128 words (512 bytes) free in TX FIFO
                        _ => 0,
                    }
                } else {
                    0
                }
            }
            0xB00..=0xBBF => {
                let ep = ((reg - 0xB00) / 0x20) as usize;
                let sub = (reg - 0xB00) % 0x20;
                if ep < NUM_EPS {
                    match sub {
                        0x00 => self.out_eps[ep].ctl,
                        0x08 => self.out_eps[ep].int,
                        0x10 => self.out_eps[ep].tsiz,
                        _ => 0,
                    }
                } else {
                    0
                }
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        // Data FIFO window: 0x1000..0x3FFFF
        if offset >= 0x1000 {
            let ep = ((offset - 0x1000) >> 12) as usize;
            let word = merge_write(0, offset, width, value);
            self.push_tx_fifo_word(ep, word, ctx);
            return;
        }

        let reg = offset & !3;
        match reg {
            REG_GOTGCTL => {
                self.gotgctl =
                    (merge_write(self.gotgctl, offset, width, value) & !0x0009_0000) | 0x0009_0000;
            }
            REG_GOTGINT => {
                self.gotgint &= !merge_write(0, offset, width, value);
            }
            REG_GAHBCFG => {
                self.gahbcfg = merge_write(self.gahbcfg, offset, width, value);
                self.maybe_start_enumeration(ctx);
                self.sync_irq(ctx);
            }
            REG_GUSBCFG => {
                self.gusbcfg = merge_write(self.gusbcfg, offset, width, value);
            }
            REG_GRSTCTL => {
                let w = merge_write(0, offset, width, value);
                if (w & 1) != 0 {
                    self.reset_core_regs();
                }
                if (w & (1 << 4)) != 0 {
                    self.rx_queue.clear();
                    self.rx_active = None;
                }
                if (w & (1 << 5)) != 0 {
                    for ep in &mut self.in_eps {
                        ep.tx_buf.clear();
                        ep.tx_remaining = 0;
                    }
                }
                self.sync_irq(ctx);
            }
            REG_GINTSTS => {
                let w = merge_write(0, offset, width, value);
                self.gintsts &= !w;
                self.sync_irq(ctx);
            }
            REG_GINTMSK => {
                self.gintmsk = merge_write(self.gintmsk, offset, width, value);
                self.maybe_start_enumeration(ctx);
                self.sync_irq(ctx);
            }
            REG_GRXFSIZ => {
                self.grxfsiz = merge_write(self.grxfsiz, offset, width, value);
            }
            REG_DIEPTXF0 => {
                self.dieptxf0 = merge_write(self.dieptxf0, offset, width, value);
            }
            0x104..=0x114 => {
                let idx = ((reg - 0x104) / 4) as usize;
                if let Some(slot) = self.dieptxf.get_mut(idx) {
                    *slot = merge_write(*slot, offset, width, value);
                }
            }
            REG_GCCFG => {
                self.gccfg = merge_write(self.gccfg, offset, width, value);
            }
            REG_DCFG => {
                self.dcfg = merge_write(self.dcfg, offset, width, value);
            }
            REG_DCTL => {
                self.dctl = merge_write(self.dctl, offset, width, value);
                self.maybe_start_enumeration(ctx);
                self.sync_irq(ctx);
            }
            REG_DIEPMSK => {
                self.diepmsk = merge_write(self.diepmsk, offset, width, value);
                self.sync_irq(ctx);
            }
            REG_DOEPMSK => {
                self.doepmsk = merge_write(self.doepmsk, offset, width, value);
                self.sync_irq(ctx);
            }
            REG_DAINTMSK => {
                self.daintmsk = merge_write(self.daintmsk, offset, width, value);
                self.sync_irq(ctx);
            }
            REG_DIEPEMPMSK => {
                self.diepempmsk = merge_write(self.diepempmsk, offset, width, value);
                self.sync_irq(ctx);
            }
            REG_PCGCCTL => {
                self.pcgcctl = merge_write(self.pcgcctl, offset, width, value);
            }
            0x900..=0x9BF => {
                let ep = ((reg - 0x900) / 0x20) as usize;
                let sub = (reg - 0x900) % 0x20;
                if ep < NUM_EPS {
                    match sub {
                        0x00 => {
                            let w = merge_write(self.in_eps[ep].ctl, offset, width, value);
                            let mut ctl = w & !(EPCTL_CNAK | EPCTL_SNAK | EPCTL_EPDIS);
                            if (w & EPCTL_CNAK) != 0 {
                                ctl &= !EPCTL_NAKSTS;
                            }
                            if (w & EPCTL_SNAK) != 0 {
                                ctl |= EPCTL_NAKSTS;
                            }
                            if (w & EPCTL_EPDIS) != 0 {
                                ctl &= !EPCTL_EPENA;
                                self.in_eps[ep].tx_remaining = 0;
                                self.in_eps[ep].tx_buf.clear();
                            }
                            self.in_eps[ep].ctl = ctl;
                            if (w & EPCTL_EPENA) != 0 && (w & EPCTL_EPDIS) == 0 {
                                let xfrsiz = if ep == 0 {
                                    (self.in_eps[ep].tsiz & 0x7F) as usize
                                } else {
                                    (self.in_eps[ep].tsiz & 0x7FFFF) as usize
                                };
                                self.in_eps[ep].tx_buf.clear();
                                self.in_eps[ep].tx_remaining = xfrsiz;
                                if xfrsiz == 0 {
                                    // Zero-length IN packet completes immediately.
                                    self.in_eps[ep].ctl &= !EPCTL_EPENA;
                                    self.in_eps[ep].tsiz = 0;
                                    self.in_eps[ep].int |= EPINT_XFRC;
                                    self.on_ep_in_complete(ep, Vec::new(), ctx);
                                }
                            }
                            self.sync_irq(ctx);
                        }
                        0x08 => {
                            let w = merge_write(0, offset, width, value);
                            self.in_eps[ep].int &= !w;
                            self.sync_irq(ctx);
                        }
                        0x10 => {
                            self.in_eps[ep].tsiz =
                                merge_write(self.in_eps[ep].tsiz, offset, width, value);
                        }
                        _ => {}
                    }
                }
            }
            0xB00..=0xBBF => {
                let ep = ((reg - 0xB00) / 0x20) as usize;
                let sub = (reg - 0xB00) % 0x20;
                if ep < NUM_EPS {
                    match sub {
                        0x00 => {
                            let w = merge_write(self.out_eps[ep].ctl, offset, width, value);
                            let mut ctl = w & !(EPCTL_CNAK | EPCTL_SNAK | EPCTL_EPDIS);
                            if (w & EPCTL_CNAK) != 0 {
                                ctl &= !EPCTL_NAKSTS;
                            }
                            if (w & EPCTL_SNAK) != 0 {
                                ctl |= EPCTL_NAKSTS;
                            }
                            if (w & EPCTL_EPDIS) != 0 {
                                ctl &= !EPCTL_EPENA;
                            }
                            self.out_eps[ep].ctl = ctl;
                            if ep == usize::from(self.cdc_out_ep) {
                                self.try_deliver_cdc_rx(ctx);
                            }
                            self.sync_irq(ctx);
                        }
                        0x08 => {
                            let w = merge_write(0, offset, width, value);
                            self.out_eps[ep].int &= !w;
                            self.sync_irq(ctx);
                        }
                        0x10 => {
                            self.out_eps[ep].tsiz =
                                merge_write(self.out_eps[ep].tsiz, offset, width, value);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        match tag {
            TAG_HOST_STEP => self.advance_host(ctx),
            TAG_RX_POLL => {
                self.rx_poll_scheduled = false;
                if self.host_stage == HostStage::Configured {
                    if (self.gintmsk & GINT_SOF) != 0 {
                        self.gintsts |= GINT_SOF;
                    }
                    self.try_deliver_cdc_rx(ctx);
                    self.sync_irq(ctx);
                    self.rx_poll_scheduled = true;
                    ctx.schedule_after(us_to_ps(2_000), TAG_RX_POLL);
                }
            }
            _ => {}
        }
    }

    fn poll_external(&mut self, ctx: &mut SimContext<'_>) {
        self.try_deliver_cdc_rx(ctx);
    }

    fn reset(&mut self) {
        self.reset_core_regs();
        self.gahbcfg = 0;
        self.gusbcfg = 0x0000_1400;
        self.gintmsk = 0;
        self.grxfsiz = 0x0000_0200;
        self.dieptxf0 = 0x0020_0200;
        self.dieptxf = [0x0020_0220; 5];
        self.gccfg = 0;
        self.dcfg = 0x0220_0000;
        self.dctl = 0x0000_0002;
        self.diepmsk = 0;
        self.doepmsk = 0;
        self.daintmsk = 0;
        self.diepempmsk = 0;
        self.pcgcctl = 0;
        self.rx_poll_scheduled = false;
        self.cdc_ctrl_iface = 0;
        self.cdc_in_ep = 1;
        self.cdc_out_ep = 1;
        self.pending_host_rx.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, NullInterruptController, PeriphId};

    #[test]
    fn otg_fs_grstctl_reports_ahbidl_and_enumerates_reset() {
        let mut otg = Stm32OtgFs::new("USB_OTG_FS", Some(67), None);
        let mut clocks = ClockTree::new();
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

        assert_ne!(
            otg.read(REG_GRSTCTL, AccessWidth::Word, &mut ctx) & (1 << 31),
            0
        );
        // Connect device + enable interrupts
        otg.write(REG_DCTL, AccessWidth::Word, 0, &mut ctx);
        otg.write(
            REG_GINTMSK,
            AccessWidth::Word,
            GINT_USBRST | GINT_ENUMDNE | GINT_RXFLVL | GINT_IEPINT | GINT_OEPINT,
            &mut ctx,
        );
        otg.write(REG_GAHBCFG, AccessWidth::Word, 1, &mut ctx);

        // Fire first host step -> USBRST
        otg.on_event(TAG_HOST_STEP, &mut ctx);
        assert_ne!(
            otg.read(REG_GINTSTS, AccessWidth::Word, &mut ctx) & GINT_USBRST,
            0
        );
        otg.write(REG_GINTSTS, AccessWidth::Word, GINT_USBRST, &mut ctx);

        // Fire second host step -> ENUMDNE
        otg.on_event(TAG_HOST_STEP, &mut ctx);
        assert_ne!(
            otg.read(REG_GINTSTS, AccessWidth::Word, &mut ctx) & GINT_ENUMDNE,
            0
        );
    }
}
