use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, ClockTree, DmaMemory, EventScheduler, InterruptController, MmioPeripheral,
    NullInterruptController, PeriphId, SimContext, WifiMedium, WifiRxFrame, ms_to_ps,
};
use rsemu_ip_esp32::{
    DESC_EOF, DESC_LEN_SHIFT, DESC_OWNER, DMA_DESC_LEN, Esp32C3Efuse, Esp32C3IntController,
    Esp32C3IntMatrixMmio, Esp32C3IntMatrixState, Esp32C3System, Esp32PhyStub, Esp32Rng,
    Esp32WifiMac, Esp32XtensaIntController, Esp32XtensaIntMatrixMmio, Esp32XtensaIntMatrixState,
    INT_RX_COMPLETE, INT_TX_COMPLETE, REG_CHANNEL, REG_INT_CLR, REG_INT_ENA, REG_INT_STATUS,
    REG_MAC_ADDR0_HIGH, REG_MAC_ADDR0_LOW, REG_RX_BASE, REG_RX_CTRL, REG_RX_LAST, REG_RX_NEXT,
    REG_TX_DMA_COMPLETE, REG_TX_SLOT0_PLCP0, REG_TX_SLOT0_START, RX_CTRL_ENABLE, RX_PKT_CTRL_LEN,
    TX_START_TRIGGER, encode_xtensa_rom_stub, xtensa_cpu_int_level,
};

struct FlatRam {
    base: u64,
    data: Vec<u8>,
}

impl FlatRam {
    fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            data: vec![0; size],
        }
    }

    fn write_u32(&mut self, addr: u64, val: u32) {
        let off = (addr - self.base) as usize;
        self.data[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }

    fn read_u32(&self, addr: u64) -> u32 {
        let off = (addr - self.base) as usize;
        u32::from_le_bytes([
            self.data[off],
            self.data[off + 1],
            self.data[off + 2],
            self.data[off + 3],
        ])
    }

    fn write_desc(&mut self, addr: u64, word0: u32, buf_ptr: u32, next_ptr: u32) {
        self.write_u32(addr, word0);
        self.write_u32(addr + 4, buf_ptr);
        self.write_u32(addr + 8, next_ptr);
    }

    fn write_slice(&mut self, addr: u64, bytes: &[u8]) {
        let off = (addr - self.base) as usize;
        self.data[off..off + bytes.len()].copy_from_slice(bytes);
    }

    fn read_slice(&self, addr: u64, len: usize) -> Vec<u8> {
        let off = (addr - self.base) as usize;
        self.data[off..off + len].to_vec()
    }
}

impl DmaMemory for FlatRam {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        if addr < self.base {
            return Err(format!("read below RAM base: {addr:#x}"));
        }
        let off = (addr - self.base) as usize;
        let end = off
            .checked_add(buf.len())
            .ok_or_else(|| "overflow".to_string())?;
        if end > self.data.len() {
            return Err(format!("read out of range: {addr:#x}"));
        }
        buf.copy_from_slice(&self.data[off..end]);
        Ok(())
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        if addr < self.base {
            return Err(format!("write below RAM base: {addr:#x}"));
        }
        let off = (addr - self.base) as usize;
        let end = off
            .checked_add(data.len())
            .ok_or_else(|| "overflow".to_string())?;
        if end > self.data.len() {
            return Err(format!("write out of range: {addr:#x}"));
        }
        self.data[off..end].copy_from_slice(data);
        Ok(())
    }
}

#[derive(Default)]
struct MockWifiState {
    tx_frames: Vec<(u8, Vec<u8>)>,
    rx_queue: VecDeque<WifiRxFrame>,
    channel: Option<u8>,
    mac: Option<[u8; 6]>,
    resets: usize,
    poll_count: usize,
}

struct MockWifiMedium {
    state: Arc<Mutex<MockWifiState>>,
}

impl WifiMedium for MockWifiMedium {
    fn tx_frame(&mut self, channel: u8, frame: &[u8]) {
        self.state
            .lock()
            .unwrap()
            .tx_frames
            .push((channel, frame.to_vec()));
    }

    fn poll_rx(&mut self, _now_ps: u64) -> Option<WifiRxFrame> {
        let mut s = self.state.lock().unwrap();
        s.poll_count += 1;
        s.rx_queue.pop_front()
    }

    fn set_channel(&mut self, channel: u8) {
        self.state.lock().unwrap().channel = Some(channel);
    }

    fn set_mac(&mut self, mac: [u8; 6]) {
        self.state.lock().unwrap().mac = Some(mac);
    }

    fn reset(&mut self) {
        self.state.lock().unwrap().resets += 1;
    }
}

#[derive(Default)]
struct RecordingIntc {
    asserted: u128,
}

impl InterruptController for RecordingIntc {
    fn raise_irq(&mut self, source: u32) {
        self.asserted |= 1u128 << source;
    }

    fn lower_irq(&mut self, source: u32) {
        self.asserted &= !(1u128 << source);
    }

    fn next_pending(&self) -> Option<rsemu_core::PendingException> {
        None
    }

    fn acknowledge(&mut self, _exc_num: u32) {}

    fn complete(&mut self, _exc_num: u32) {}

    fn has_wake_event(&self) -> bool {
        self.asserted != 0
    }

    fn reset(&mut self) {
        self.asserted = 0;
    }
}

#[test]
fn rng_is_nonzero_deterministic_and_supports_offsets() {
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    let mut rng_a = Esp32Rng::new("RNG", 0x0B0, 0x1234_5678_9ABC_DEF0);
    let mut rng_b = Esp32Rng::new("RNG", 0x0B0, 0x1234_5678_9ABC_DEF0);
    let mut rng_zero = Esp32Rng::new("RNG0", 0x110, 0);
    let mut rng_esp32 = Esp32Rng::new("RNG32", 0x144, 42);
    let mut rng_lp_peri = Esp32Rng::new("RNG_LP", 0x008, 0xCAFE_BABE_1234_5678);

    let mut ctx = SimContext::new(
        0,
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );

    let seq_a: Vec<u32> = (0..16)
        .map(|_| rng_a.read(0x0B0, AccessWidth::Word, &mut ctx))
        .collect();
    let seq_b: Vec<u32> = (0..16)
        .map(|_| rng_b.read(0x0B0, AccessWidth::Word, &mut ctx))
        .collect();
    assert_eq!(seq_a, seq_b);
    assert!(seq_a.iter().all(|&v| v != 0));
    assert_ne!(seq_a[0], seq_a[1]);
    assert_eq!(rng_a.read(0x000, AccessWidth::Word, &mut ctx), 0);

    rng_a.reset();
    assert_eq!(rng_a.read(0x0B0, AccessWidth::Word, &mut ctx), seq_a[0]);

    assert_ne!(rng_zero.read(0x110, AccessWidth::Word, &mut ctx), 0);
    assert_ne!(rng_esp32.read(0x144, AccessWidth::Word, &mut ctx), 0);
    // ESP32-C6 / ESP32-H2 LP_PERI RNG_DATA offset (0x08).
    assert_eq!(rng_lp_peri.read(0x000, AccessWidth::Word, &mut ctx), 0);
    let lp0 = rng_lp_peri.read(0x008, AccessWidth::Word, &mut ctx);
    let lp1 = rng_lp_peri.read(0x008, AccessWidth::Word, &mut ctx);
    assert_ne!(lp0, 0);
    assert_ne!(lp1, 0);
    assert_ne!(lp0, lp1);
}

#[test]
fn syscon_software_irqs_raise_and_lower() {
    let state = Esp32C3IntMatrixState::shared();
    let mut intc = Esp32C3IntController::new(state.clone());
    let mut mtx = Esp32C3IntMatrixMmio::new("INT_MTX", state);
    let mut sys = Esp32C3System::with_sw_irqs("SYSTEM", [Some(50), Some(51), Some(52), Some(53)]);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;

    for (i, src) in [50u32, 51, 52, 53].into_iter().enumerate() {
        let reg = 0x0028 + (i as u64) * 4;
        let line = (i + 1) as u32;
        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            mtx.write(u64::from(src) * 4, AccessWidth::Word, line, &mut ctx);
            mtx.write(0x104, AccessWidth::Word, 1 << line, &mut ctx);
            sys.write(reg, AccessWidth::Word, 1, &mut ctx);
        }
        assert_eq!(intc.next_pending().map(|p| p.number), Some(line));

        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            sys.write(reg, AccessWidth::Word, 0, &mut ctx);
        }
        assert!(intc.next_pending().is_none());
    }
}

#[test]
fn efuse_default_mac_and_with_words_override() {
    let mut efuse = Esp32C3Efuse::new("EFUSE");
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

    let w0 = efuse.read(0x044, AccessWidth::Word, &mut ctx);
    let w1 = efuse.read(0x048, AccessWidth::Word, &mut ctx);
    let w3 = efuse.read(0x050, AccessWidth::Word, &mut ctx);
    assert_eq!(w0, 0x0012_3456);
    assert_eq!(w1 & 0xFFFF, 0x0200);
    assert_eq!(w3, 3 << 18);

    // Reconstruct ESP32-C3 MAC bytes in network order: [w1[1], w1[0], w0[3], w0[2], w0[1], w0[0]]
    let b0 = w0.to_le_bytes();
    let b1 = w1.to_le_bytes();
    let mac = [b1[1], b1[0], b0[3], b0[2], b0[1], b0[0]];
    assert_eq!(mac, [0x02, 0x00, 0x00, 0x12, 0x34, 0x56]);
    assert_eq!(mac[0] & 0x03, 0x02); // unicast, locally administered

    let mut custom = HashMap::new();
    custom.insert(0x044, 0xAABB_CCDD);
    let mut custom_efuse = Esp32C3Efuse::with_words("EFUSE_CUSTOM", custom);
    assert_eq!(
        custom_efuse.read(0x044, AccessWidth::Word, &mut ctx),
        0xAABB_CCDD
    );
    assert_eq!(custom_efuse.read(0x048, AccessWidth::Word, &mut ctx), 0);
    assert_eq!(custom_efuse.read(0x050, AccessWidth::Word, &mut ctx), 0);
}

#[test]
fn wifi_mac_tx_chain_cycle_guard_and_irq() {
    let medium_state = Arc::new(Mutex::new(MockWifiState::default()));
    let mut mac = Esp32WifiMac::new(
        "WIFI_MAC",
        Some(0),
        Some(Box::new(MockWifiMedium {
            state: medium_state.clone(),
        })),
    );
    let mut ram = FlatRam::new(0x3FC8_0000, 0x4000);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut intc = RecordingIntc::default();
    let mut stop = false;

    // Two-descriptor TX chain (buf1 = "HELLO_", buf2 = "WIFI")
    let desc1 = 0x3FC8_0100u64;
    let desc2 = 0x3FC8_0120u64;
    let buf1 = 0x3FC8_0200u64;
    let buf2 = 0x3FC8_0240u64;
    ram.write_slice(buf1, b"HELLO_");
    ram.write_slice(buf2, b"WIFI");
    ram.write_desc(
        desc1,
        DESC_OWNER | (6 << DESC_LEN_SHIFT) | 64,
        buf1 as u32,
        desc2 as u32,
    );
    ram.write_desc(
        desc2,
        DESC_OWNER | DESC_EOF | (4 << DESC_LEN_SHIFT) | 64,
        buf2 as u32,
        0,
    );

    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.write(REG_CHANNEL, AccessWidth::Word, 6, &mut ctx);
        mac.write(REG_MAC_ADDR0_LOW, AccessWidth::Word, 0x1200_0002, &mut ctx);
        mac.write(REG_MAC_ADDR0_HIGH, AccessWidth::Word, 0x5634, &mut ctx);
        mac.write(
            REG_INT_ENA,
            AccessWidth::Word,
            INT_TX_COMPLETE | INT_RX_COMPLETE,
            &mut ctx,
        );
        mac.write(
            REG_TX_SLOT0_PLCP0,
            AccessWidth::Word,
            desc1 as u32,
            &mut ctx,
        );
        mac.write(
            REG_TX_SLOT0_START,
            AccessWidth::Word,
            TX_START_TRIGGER,
            &mut ctx,
        );

        assert_eq!(
            mac.read(REG_INT_STATUS, AccessWidth::Word, &mut ctx),
            INT_TX_COMPLETE
        );
        assert_eq!(
            mac.read(REG_TX_DMA_COMPLETE, AccessWidth::Word, &mut ctx),
            TX_START_TRIGGER
        );
        assert_eq!(
            mac.read(REG_TX_SLOT0_START, AccessWidth::Word, &mut ctx) & TX_START_TRIGGER,
            0
        );
        // Unmodeled register backing storage
        mac.write(0x03FC, AccessWidth::Word, 0xDEAD_BEEF, &mut ctx);
        assert_eq!(mac.read(0x03FC, AccessWidth::Word, &mut ctx), 0xDEAD_BEEF);
    }

    assert_eq!(intc.asserted & 1, 1);
    assert_eq!(ram.read_u32(desc1) & DESC_OWNER, 0);
    assert_eq!(ram.read_u32(desc2) & DESC_OWNER, 0);
    {
        let ms = medium_state.lock().unwrap();
        assert_eq!(ms.channel, Some(6));
        assert_eq!(ms.mac, Some([0x02, 0x00, 0x00, 0x12, 0x34, 0x56]));
        assert_eq!(ms.tx_frames, vec![(6, b"HELLO_WIFI".to_vec())]);
    }

    // Clear IRQ via W1C
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.write(REG_INT_CLR, AccessWidth::Word, INT_TX_COMPLETE, &mut ctx);
    }
    assert_eq!(intc.asserted, 0);

    // Self-looping cyclic descriptor must terminate safely and still send payload once
    let cyc_desc = 0x3FC8_0300u64;
    let cyc_buf = 0x3FC8_0340u64;
    ram.write_slice(cyc_buf, b"LOOP");
    ram.write_desc(
        cyc_desc,
        DESC_OWNER | (4 << DESC_LEN_SHIFT) | 64,
        cyc_buf as u32,
        cyc_desc as u32,
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.write(
            REG_TX_SLOT0_PLCP0,
            AccessWidth::Word,
            cyc_desc as u32,
            &mut ctx,
        );
        mac.write(
            REG_TX_SLOT0_START,
            AccessWidth::Word,
            TX_START_TRIGGER,
            &mut ctx,
        );
    }
    assert_eq!(medium_state.lock().unwrap().tx_frames.len(), 2);
}

#[test]
fn wifi_mac_rx_scheduled_poll_header_and_disable() {
    let medium_state = Arc::new(Mutex::new(MockWifiState::default()));
    {
        let mut ms = medium_state.lock().unwrap();
        for i in 0..5u8 {
            ms.rx_queue.push_back(WifiRxFrame {
                data: vec![0x80, 0x00, i, 0xAA],
                rssi: -45,
                channel: 11,
            });
        }
    }

    let mut mac = Esp32WifiMac::new(
        "WIFI_MAC",
        Some(0),
        Some(Box::new(MockWifiMedium {
            state: medium_state.clone(),
        })),
    );
    let mut ram = FlatRam::new(0x3FC8_0000, 0x4000);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut intc = RecordingIntc::default();
    let mut stop = false;

    // 5-descriptor circular RX ring
    let base = 0x3FC8_1000u64;
    let buf_base = 0x3FC8_2000u64;
    for i in 0..5u64 {
        let d = base + i * (DMA_DESC_LEN as u64);
        let next = base + ((i + 1) % 5) * (DMA_DESC_LEN as u64);
        let buf = buf_base + i * 128;
        ram.write_desc(d, DESC_OWNER | 128, buf as u32, next as u32);
    }

    // No event scheduled before RX is enabled
    assert!(sched.next_fire_time().is_none());

    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.write(REG_INT_ENA, AccessWidth::Word, INT_RX_COMPLETE, &mut ctx);
        mac.write(REG_RX_BASE, AccessWidth::Word, base as u32, &mut ctx);
        mac.write(REG_RX_CTRL, AccessWidth::Word, RX_CTRL_ENABLE, &mut ctx);
    }

    // Must schedule coarse 1 ms virtual time tick
    assert_eq!(sched.next_fire_time(), Some(ms_to_ps(1)));

    // Fire tick 1: caps at 4 frames drained
    let ev1 = sched.pop_due(ms_to_ps(1)).expect("1ms rx tick");
    {
        let mut ctx = SimContext::new(
            ms_to_ps(1),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.on_event(ev1.tag, &mut ctx);
        assert_eq!(
            mac.read(REG_INT_STATUS, AccessWidth::Word, &mut ctx),
            INT_RX_COMPLETE
        );
        assert_eq!(
            mac.read(REG_RX_LAST, AccessWidth::Word, &mut ctx),
            (base + 3 * DMA_DESC_LEN as u64) as u32
        );
        assert_eq!(
            mac.read(REG_RX_NEXT, AccessWidth::Word, &mut ctx),
            (base + 4 * DMA_DESC_LEN as u64) as u32
        );
    }
    assert_eq!(intc.asserted & 1, 1);
    assert_eq!(medium_state.lock().unwrap().rx_queue.len(), 1);
    assert_eq!(sched.next_fire_time(), Some(ms_to_ps(2)));

    // Verify 28-byte wifi_pkt_rx_ctrl_t header and payload in slot 0
    let desc0_w0 = ram.read_u32(base);
    assert_eq!(desc0_w0 & DESC_OWNER, 0);
    assert_ne!(desc0_w0 & DESC_EOF, 0);
    let rx_len = ((desc0_w0 >> DESC_LEN_SHIFT) & 0x0FFF) as usize;
    assert_eq!(rx_len, RX_PKT_CTRL_LEN + 4);

    let pkt0 = ram.read_slice(buf_base, rx_len);
    let w0 = u32::from_le_bytes(pkt0[0..4].try_into().unwrap());
    let w2 = u32::from_le_bytes(pkt0[8..12].try_into().unwrap());
    let w3 = u32::from_le_bytes(pkt0[12..16].try_into().unwrap());
    let w6 = u32::from_le_bytes(pkt0[24..28].try_into().unwrap());
    assert_eq!((w0 & 0xFF) as u8 as i8, -45);
    assert_eq!((w2 >> 16) & 0x0F, 11);
    assert_eq!(w3, 1_000); // 1 ms = 1000 us
    assert_eq!(w6 & 0x0FFF, 4);
    assert_eq!(&pkt0[RX_PKT_CTRL_LEN..], &[0x80, 0x00, 0, 0xAA]);

    // Fire tick 2: drains 5th frame
    let ev2 = sched.pop_due(ms_to_ps(2)).expect("2ms rx tick");
    {
        let mut ctx = SimContext::new(
            ms_to_ps(2),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.on_event(ev2.tag, &mut ctx);
    }
    assert!(medium_state.lock().unwrap().rx_queue.is_empty());

    // Disabling RX cancels pending event
    {
        let mut ctx = SimContext::new(
            ms_to_ps(2),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(7),
            &mut stop,
            Some(&mut ram),
        );
        mac.write(REG_RX_CTRL, AccessWidth::Word, 0, &mut ctx);
    }
    assert!(sched.pop_due(ms_to_ps(10)).is_none());
}

#[test]
fn phy_stub_presets_rw_and_reset() {
    let mut presets = HashMap::new();
    presets.insert(0x010, 0x0000_000F);
    let mut phy = Esp32PhyStub::with_presets("PHY", presets);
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
    assert_eq!(phy.read(0x010, AccessWidth::Word, &mut ctx), 0x0F);
    phy.write(0x010, AccessWidth::Byte, 0xA5, &mut ctx);
    assert_eq!(phy.read(0x010, AccessWidth::Word, &mut ctx), 0xA5);
    phy.write(0x024, AccessWidth::Word, 0x1234_5678, &mut ctx);
    assert_eq!(phy.read(0x024, AccessWidth::Word, &mut ctx), 0x1234_5678);

    phy.reset();
    assert_eq!(phy.read(0x010, AccessWidth::Word, &mut ctx), 0x0F);
    assert_eq!(phy.read(0x024, AccessWidth::Word, &mut ctx), 0);
}

#[test]
fn xtensa_int_matrix_routing_levels_and_priority_polarity() {
    assert_eq!(xtensa_cpu_int_level(0), 1);
    assert_eq!(xtensa_cpu_int_level(19), 2);
    assert_eq!(xtensa_cpu_int_level(22), 3);
    assert_eq!(xtensa_cpu_int_level(24), 4);
    assert_eq!(xtensa_cpu_int_level(26), 5);
    assert_eq!(xtensa_cpu_int_level(14), 7);

    let state = Esp32XtensaIntMatrixState::shared();
    let mut intc = Esp32XtensaIntController::new(state.clone());
    let mut mmio = Esp32XtensaIntMatrixMmio::new("XTENSA_INT_MTX", state);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;

    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        // Unmapped sources default to line 16 (internal Timer2) and must not raise external IRQ.
        assert_eq!(mmio.read(0, AccessWidth::Word, &mut ctx), 16);
        // Map source 0 -> line 0 (L1), source 5 -> line 19 (L2), source 99 -> line 26 (L5), source 1 -> line 14 (NMI L7)
        mmio.write(0, AccessWidth::Word, 0, &mut ctx);
        mmio.write(5 * 4, AccessWidth::Word, 19, &mut ctx);
        mmio.write(99 * 4, AccessWidth::Word, 26, &mut ctx);
        mmio.write(4, AccessWidth::Word, 14, &mut ctx);
    }

    intc.raise_irq(0); // L1 -> prio 14
    let p0 = intc.next_pending().unwrap();
    assert_eq!((p0.number, p0.priority), (0, 14));

    intc.raise_irq(5); // L2 -> prio 13 (smaller = more urgent)
    let p5 = intc.next_pending().unwrap();
    assert_eq!((p5.number, p5.priority), (19, 13));

    intc.raise_irq(99); // L5 -> prio 10
    let p99 = intc.next_pending().unwrap();
    assert_eq!((p99.number, p99.priority), (26, 10));

    intc.raise_irq(1); // NMI L7 -> prio 8
    let p1 = intc.next_pending().unwrap();
    assert_eq!((p1.number, p1.priority), (14, 8));

    // Verify INTR_STATUS_0..3
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(
            mmio.read(0x190, AccessWidth::Word, &mut ctx),
            (1 << 0) | (1 << 1) | (1 << 5)
        );
        assert_eq!(
            mmio.read(0x19C, AccessWidth::Word, &mut ctx),
            1 << (99 - 96)
        );
    }

    // Acknowledge NMI -> L5 becomes next highest
    intc.acknowledge(14);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(26));
    intc.lower_irq(1);
    intc.complete(14);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(26));
}

#[test]
fn xtensa_rom_stubs_encode_valid_windowed_abi_bytes() {
    assert_eq!(
        encode_xtensa_rom_stub("ret_zero").unwrap(),
        vec![0x36, 0x41, 0x00, 0x0C, 0x02, 0x1D, 0xF0]
    );
    assert_eq!(
        encode_xtensa_rom_stub("nop").unwrap(),
        vec![0x36, 0x41, 0x00, 0x0C, 0x02, 0x1D, 0xF0]
    );
    assert_eq!(
        encode_xtensa_rom_stub("ret_one").unwrap(),
        vec![0x36, 0x41, 0x00, 0x0C, 0x12, 0x1D, 0xF0]
    );
    assert_eq!(
        encode_xtensa_rom_stub("reset_reason").unwrap(),
        vec![0x36, 0x41, 0x00, 0x0C, 0x12, 0x1D, 0xF0]
    );
    assert_eq!(
        encode_xtensa_rom_stub("ret_0xff").unwrap(),
        vec![0x36, 0x41, 0x00, 0x22, 0xA0, 0xFF, 0x1D, 0xF0]
    );
    assert_eq!(
        encode_xtensa_rom_stub("delay_us").unwrap(),
        vec![
            0x36, 0x41, 0x00, 0x16, 0x42, 0x00, 0x0B, 0x22, 0x56, 0xA2, 0xFF, 0x1D, 0xF0
        ]
    );
    assert!(encode_xtensa_rom_stub("nonexistent").is_err());
}

#[test]
fn xtensa_int_matrix_dual_core_routing() {
    let state = Esp32XtensaIntMatrixState::shared();
    let mut intc0 = Esp32XtensaIntController::for_core(state.clone(), 0);
    let mut intc1 = Esp32XtensaIntController::for_core(state.clone(), 1);
    let mut mmio0 = Esp32XtensaIntMatrixMmio::for_core("XTENSA_INT_MTX_C0", state.clone(), 0);
    let mut mmio1 = Esp32XtensaIntMatrixMmio::for_core("XTENSA_INT_MTX_C1", state, 1);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;

    // Source 10 mapped ONLY to Core 1 (line 19, L2).
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc1,
            PeriphId(0),
            &mut stop,
            None,
        );
        mmio1.write(10 * 4, AccessWidth::Word, 19, &mut ctx);
    }
    intc0.raise_irq(10);
    assert!(
        intc0.next_pending().is_none(),
        "source 10 mapped only to Core 1 must not appear on Core 0"
    );
    assert_eq!(intc1.next_pending().map(|p| p.number), Some(19));

    // Shared status visible from Core 0's MMIO view too.
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc0,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(mmio0.read(0x190, AccessWidth::Word, &mut ctx), 1 << 10);
    }

    intc1.lower_irq(10);
    assert!(intc1.next_pending().is_none());

    // Source 70 (in source_status[1]) mapped to BOTH Core 0 (line 26, L5) and Core 1 (line 22, L3).
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc0,
            PeriphId(0),
            &mut stop,
            None,
        );
        mmio0.write(70 * 4, AccessWidth::Word, 26, &mut ctx);
    }
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc1,
            PeriphId(0),
            &mut stop,
            None,
        );
        mmio1.write(70 * 4, AccessWidth::Word, 22, &mut ctx);
    }

    // Raising from Core 0 delivers independently to both cores.
    intc0.raise_irq(70);
    let p0 = intc0.next_pending().unwrap();
    let p1 = intc1.next_pending().unwrap();
    assert_eq!((p0.number, p0.priority), (26, 10));
    assert_eq!((p1.number, p1.priority), (22, 12));

    // Acknowledging on Core 0 must not suppress Core 1.
    intc0.acknowledge(26);
    assert!(intc0.next_pending().is_none());
    assert_eq!(intc1.next_pending().map(|p| p.number), Some(22));

    // Verify INTR_STATUS_2 reflects bit (70 - 64).
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc1,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(mmio1.read(0x198, AccessWidth::Word, &mut ctx), 1 << 6);
    }

    // Lowering from Core 1 clears pending on Core 1 (and after complete, Core 0 too).
    intc1.lower_irq(70);
    assert!(intc1.next_pending().is_none());
    intc0.complete(26);
    assert!(intc0.next_pending().is_none());
}
