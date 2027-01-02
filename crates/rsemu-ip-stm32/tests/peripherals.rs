use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, ClockTree, EventScheduler, I2cSlave, InterruptController, MmioPeripheral,
    NullInterruptController, PeriphId, SimContext, SpiSlave, UartDevice, ms_to_ps,
};

use rsemu_ip_stm32::{
    ArmNvicController, ArmNvicState, RccVariant, Stm32DmaV1, Stm32DmaV2, Stm32I2cV1, Stm32I2cV2,
    Stm32Rcc, Stm32SpiV1, Stm32SpiV2, Stm32Timer, Stm32UsartV1, Stm32UsartV2, SysTickMmio,
};

struct BufUart {
    tx: Arc<Mutex<Vec<u8>>>,
    rx: Arc<Mutex<VecDeque<u8>>>,
}

impl UartDevice for BufUart {
    fn on_tx(&mut self, byte: u8) {
        self.tx.lock().unwrap().push(byte);
    }
    fn poll_rx(&mut self) -> Option<u8> {
        self.rx.lock().unwrap().pop_front()
    }
    fn reset(&mut self) {}
}

struct XorSpi(u8);
impl SpiSlave for XorSpi {
    fn transfer(&mut self, mosi: u8) -> u8 {
        mosi ^ self.0
    }
    fn chip_select(&mut self, _active: bool) {}
    fn reset(&mut self) {}
}

struct RecordI2c {
    addr: u8,
    bytes: Arc<Mutex<Vec<u8>>>,
    stops: Arc<Mutex<u32>>,
}
impl I2cSlave for RecordI2c {
    fn address(&mut self, addr7: u8, _read: bool) -> bool {
        addr7 == self.addr
    }
    fn write_byte(&mut self, data: u8) {
        self.bytes.lock().unwrap().push(data);
    }
    fn read_byte(&mut self) -> u8 {
        0x5A
    }
    fn stop(&mut self) {
        *self.stops.lock().unwrap() += 1;
    }
    fn reset(&mut self) {}
}

#[derive(Default)]
struct MemBuf(Vec<u8>);
impl rsemu_core::DmaMemory for MemBuf {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let off = addr as usize;
        buf.copy_from_slice(&self.0[off..off + buf.len()]);
        Ok(())
    }
    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let off = addr as usize;
        self.0[off..off + data.len()].copy_from_slice(data);
        Ok(())
    }
}

#[test]
fn systick_fires_at_exact_1ms_without_divider() {
    let state = ArmNvicState::shared(0x410F_C241);
    let mut intc = ArmNvicController::new(state.clone());
    let mut systick = SysTickMmio::new(state);
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    clocks.set_hz("hclk", 16_000_000);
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
        systick.write(0x04, AccessWidth::Word, 15_999, &mut ctx); // 16,000 ticks @ 16MHz = 1ms
        systick.write(0x08, AccessWidth::Word, 0, &mut ctx);
        systick.write(0x00, AccessWidth::Word, 0b111, &mut ctx); // ENABLE | TICKINT | CLKSOURCE=HCLK
    }

    assert_eq!(sched.next_fire_time(), Some(ms_to_ps(1)));
    let ev = sched
        .pop_due(ms_to_ps(1))
        .expect("expected SysTick event at 1ms");
    let mut ctx = SimContext::new(
        ev.fire_at_ps,
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    systick.on_event(ev.tag, &mut ctx);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(15));
}

#[test]
fn systick_cvr_clamps_to_zero_until_event_fires() {
    let state = ArmNvicState::shared(0x410F_C241);
    let mut intc = ArmNvicController::new(state.clone());
    let mut systick = SysTickMmio::new(state);
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    clocks.set_hz("hclk", 16_000_000);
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
        systick.write(0x04, AccessWidth::Word, 15_999, &mut ctx); // 1ms period
        systick.write(0x08, AccessWidth::Word, 0, &mut ctx);
        systick.write(0x00, AccessWidth::Word, 0b111, &mut ctx);
    }

    // Halfway through the period CVR is ~8000.
    {
        let mut ctx = SimContext::new(
            ms_to_ps(1) / 2,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        let mid = systick.read(0x08, AccessWidth::Word, &mut ctx);
        assert!(mid > 7_000 && mid < 9_000, "unexpected mid CVR={mid}");
    }

    // Slightly past 1ms before on_event() runs: CVR must clamp at 0 instead of pre-wrapping.
    {
        let mut ctx = SimContext::new(
            ms_to_ps(1) + 500_000,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(systick.read(0x08, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(
            systick.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 16),
            0
        );
    }

    // Once on_event() fires, CVR reloads to period - 1 and COUNTFLAG asserts.
    let ev = sched.pop_due(ms_to_ps(1)).expect("expected SysTick event");
    {
        let mut ctx = SimContext::new(
            ev.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        systick.on_event(ev.tag, &mut ctx);
        assert_eq!(systick.read(0x08, AccessWidth::Word, &mut ctx), 15_999);
        assert_ne!(
            systick.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 16),
            0
        );
        assert_eq!(intc.next_pending().map(|p| p.number), Some(15));
    }
}

#[test]
fn rcc_f4_switches_pll_to_168mhz() {
    let mut rcc = Stm32Rcc::new("RCC", RccVariant::F4, 16_000_000, 8_000_000);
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

    // Enable HSE (bit16), configure PLL: M=8, N=336, P=2 (0), PLLSRC=HSE (bit22)
    rcc.write(0x00, AccessWidth::Word, (1 << 16) | (1 << 24), &mut ctx);
    let pllcfgr = 8 | (336 << 6) | (1 << 22);
    rcc.write(0x04, AccessWidth::Word, pllcfgr, &mut ctx);
    // Select PLL (SW=2), APB1=/4 (PPRE1=5<<10), APB2=/2 (PPRE2=4<<13)
    rcc.write(0x08, AccessWidth::Word, 2 | (5 << 10) | (4 << 13), &mut ctx);

    assert_eq!(clocks.hz("cpu"), 168_000_000);
    assert_eq!(clocks.hz("pclk1"), 42_000_000);
    assert_eq!(clocks.hz("pclk2"), 84_000_000);
}

#[test]
fn usart_v1_and_v2_lazy_baud_timing() {
    let tx1 = Arc::new(Mutex::new(Vec::new()));
    let rx1 = Arc::new(Mutex::new(VecDeque::from([0x41u8])));
    let mut u1 = Stm32UsartV1::new(
        "USART1",
        "pclk2",
        Some(37),
        Some(Box::new(BufUart {
            tx: tx1.clone(),
            rx: rx1,
        })),
    );
    let mut clocks = ClockTree::new();
    clocks.set_hz("pclk2", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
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
        u1.write(0x08, AccessWidth::Word, 16_000_000 / 115_200, &mut ctx);
        u1.write(0x04, AccessWidth::Byte, b'H' as u32, &mut ctx);
        let sr_busy = u1.read(0x00, AccessWidth::Word, &mut ctx);
        assert_eq!(sr_busy & (1 << 7), 0); // TXE=0 immediately
        assert_ne!(sr_busy & (1 << 5), 0); // RXNE=1
    }
    // Polling mode must NOT insert a global event!
    assert!(sched.next_fire_time().is_none());
    let mut ctx_later = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    let sr_done = u1.read(0x00, AccessWidth::Word, &mut ctx_later);
    assert_ne!(sr_done & (1 << 7), 0); // TXE=1 after frame time
    assert_eq!(u1.read(0x04, AccessWidth::Byte, &mut ctx_later), 0x41);
    assert_eq!(*tx1.lock().unwrap(), vec![b'H']);

    // USART v2 basic TX/RX/TEACK check
    let tx2 = Arc::new(Mutex::new(Vec::new()));
    let mut u2 = Stm32UsartV2::new(
        "USART2",
        "pclk2",
        Some(38),
        Some(Box::new(BufUart {
            tx: tx2.clone(),
            rx: Arc::new(Mutex::new(VecDeque::new())),
        })),
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        u2.write(0x0C, AccessWidth::Word, 16_000_000 / 115_200, &mut ctx);
        u2.write(0x00, AccessWidth::Word, (1 << 0) | (1 << 3), &mut ctx); // UE | TE
        let isr = u2.read(0x1C, AccessWidth::Word, &mut ctx);
        assert_ne!(isr & (1 << 21), 0); // TEACK
        u2.write(0x28, AccessWidth::Byte, b'Z' as u32, &mut ctx);
        assert_eq!(u2.read(0x1C, AccessWidth::Word, &mut ctx) & (1 << 7), 0);
    }
    let mut ctx_later2 = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(1),
        &mut stop,
        None,
    );
    assert_ne!(
        u2.read(0x1C, AccessWidth::Word, &mut ctx_later2) & (1 << 7),
        0
    );
    // ICR.TCCF (bit 6) must clear TC and keep it cleared until next transmission.
    u2.write(0x20, AccessWidth::Word, 1 << 6, &mut ctx_later2);
    assert_eq!(
        u2.read(0x1C, AccessWidth::Word, &mut ctx_later2) & (1 << 6),
        0
    );
    assert_eq!(*tx2.lock().unwrap(), vec![b'Z']);
}

#[test]
fn spi_and_i2c_v1_v2_protocol_and_timing() {
    let mut clocks = ClockTree::new();
    clocks.set_hz("pclk1", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    let mut spi1 = Stm32SpiV1::new("SPI1", "pclk1", Some(35), Some(Box::new(XorSpi(0xFF))));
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
        spi1.write(0x0C, AccessWidth::Byte, 0xA5, &mut ctx);
        assert_ne!(spi1.read(0x08, AccessWidth::Word, &mut ctx) & (1 << 7), 0); // BSY
    }
    let mut ctx2 = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    assert_eq!(spi1.read(0x0C, AccessWidth::Byte, &mut ctx2), 0x5A);
    // 16-bit DFF=1, LSBFIRST=0 (MSB first)
    spi1.write(0x00, AccessWidth::Word, 1 << 11, &mut ctx2);
    spi1.write(0x0C, AccessWidth::HalfWord, 0xCAFE, &mut ctx2);
    let mut ctx2b = SimContext::new(
        ms_to_ps(2),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    assert_eq!(spi1.read(0x0C, AccessWidth::HalfWord, &mut ctx2b), 0x3501);

    let mut spi2 = Stm32SpiV2::new("SPI2", "pclk1", Some(36), Some(Box::new(XorSpi(0x00))));
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        spi2.write(0x04, AccessWidth::Word, 0x0700 | (1 << 12), &mut ctx); // FRXTH
        spi2.write(0x0C, AccessWidth::HalfWord, 0x3412, &mut ctx);
    }
    let mut ctx3 = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(1),
        &mut stop,
        None,
    );
    assert_ne!(spi2.read(0x08, AccessWidth::Word, &mut ctx3) & 1, 0); // RXNE
    assert_eq!(spi2.read(0x0C, AccessWidth::Byte, &mut ctx3), 0x12);
    assert_eq!(spi2.read(0x0C, AccessWidth::Byte, &mut ctx3), 0x34);
    // 16-bit DS=15, LSBFIRST=0 sends MSB (0x12) then LSB (0x34).
    let tx_log = Arc::new(Mutex::new(Vec::new()));
    struct LogSpi(Arc<Mutex<Vec<u8>>>);
    impl SpiSlave for LogSpi {
        fn transfer(&mut self, mosi: u8) -> u8 {
            self.0.lock().unwrap().push(mosi);
            mosi ^ 0xFF
        }
        fn chip_select(&mut self, _active: bool) {}
        fn reset(&mut self) {}
    }
    let mut spi2_16 = Stm32SpiV2::new(
        "SPI2_16",
        "pclk1",
        None,
        Some(Box::new(LogSpi(tx_log.clone()))),
    );
    spi2_16.write(0x04, AccessWidth::Word, 0x0F00, &mut ctx3);
    spi2_16.write(0x0C, AccessWidth::HalfWord, 0x1234, &mut ctx3);
    assert_eq!(*tx_log.lock().unwrap(), vec![0x12, 0x34]);
    assert_eq!(spi2_16.read(0x0C, AccessWidth::HalfWord, &mut ctx3), 0xEDCB);

    // I2C v1 & v2
    let bytes1 = Arc::new(Mutex::new(Vec::new()));
    let stops1 = Arc::new(Mutex::new(0u32));
    let mut i2c1 = Stm32I2cV1::new(
        "I2C1",
        "pclk1",
        Some(31),
        Some(Box::new(RecordI2c {
            addr: 0x3C,
            bytes: bytes1.clone(),
            stops: stops1.clone(),
        })),
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(2),
            &mut stop,
            None,
        );
        i2c1.write(0x00, AccessWidth::Word, 1 << 8, &mut ctx); // START
        i2c1.write(0x10, AccessWidth::Byte, 0x3C << 1, &mut ctx);
        assert_ne!(i2c1.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 1), 0); // ADDR
        let _ = i2c1.read(0x18, AccessWidth::Word, &mut ctx); // clear ADDR
        i2c1.write(0x10, AccessWidth::Byte, 0xAB, &mut ctx);
        i2c1.write(0x00, AccessWidth::Word, 1 << 9, &mut ctx); // STOP
    }
    assert_eq!(*bytes1.lock().unwrap(), vec![0xAB]);
    assert_eq!(*stops1.lock().unwrap(), 1);

    let bytes2 = Arc::new(Mutex::new(Vec::new()));
    let stops2 = Arc::new(Mutex::new(0u32));
    let mut i2c2 = Stm32I2cV2::new(
        "I2C2",
        "pclk1",
        Some(33),
        Some(Box::new(RecordI2c {
            addr: 0x3C,
            bytes: bytes2.clone(),
            stops: stops2.clone(),
        })),
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(3),
            &mut stop,
            None,
        );
        i2c2.write(
            0x04,
            AccessWidth::Word,
            (0x3C << 1) | (1 << 16) | (1 << 25) | (1 << 13),
            &mut ctx,
        );
        i2c2.write(0x28, AccessWidth::Byte, 0xCD, &mut ctx);
    }
    assert_eq!(*bytes2.lock().unwrap(), vec![0xCD]);
    assert_eq!(*stops2.lock().unwrap(), 1);
}

#[test]
fn timer_and_dma_v1_v2_timing_and_transfer() {
    let state = ArmNvicState::shared(0x410F_C241);
    let mut intc = ArmNvicController::new(state.clone());
    // Enable IRQ 28 (TIM2) and IRQ 11 (DMA1)
    let mut clocks = ClockTree::new();
    clocks.set_hz("pclk1", 16_000_000);
    clocks.set_hz("hclk", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut stop = false;
    let mut nvic = rsemu_ip_stm32::NvicMmio::new(state);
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
        nvic.write(0x00, AccessWidth::Word, (1 << 28) | (1 << 11), &mut ctx);
    }

    let mut tim = Stm32Timer::new("TIM2", "pclk1", Some(28));
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        tim.write(0x28, AccessWidth::Word, 15, &mut ctx); // 1MHz tick
        tim.write(0x2C, AccessWidth::Word, 999, &mut ctx); // 1000 ticks = 1ms
        tim.write(0x0C, AccessWidth::Word, 1, &mut ctx); // UIE
        tim.write(0x00, AccessWidth::Word, 1, &mut ctx); // CEN
    }
    let ev = sched
        .pop_due(ms_to_ps(1))
        .expect("expected TIM2 update event");
    assert_eq!(ev.fire_at_ps, ms_to_ps(1));
    {
        let mut ctx = SimContext::new(
            ev.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        tim.on_event(ev.tag, &mut ctx);
        assert_eq!(tim.read(0x10, AccessWidth::Word, &mut ctx) & 1, 1); // UIF
        tim.write(0x10, AccessWidth::Word, 0, &mut ctx); // W0C clears UIF
        assert_eq!(tim.read(0x10, AccessWidth::Word, &mut ctx) & 1, 0);
    }

    // DMA v1 M2M
    let mut mem = MemBuf(vec![0u8; 64]);
    mem.0[0..4].copy_from_slice(&[1, 2, 3, 4]);
    let mut dma1 = Stm32DmaV1::new(
        "DMA1",
        "hclk",
        [Some(11), None, None, None, None, None, None],
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(2),
            &mut stop,
            Some(&mut mem),
        );
        dma1.write(0x0C, AccessWidth::Word, 4, &mut ctx); // CNDTR
        dma1.write(0x10, AccessWidth::Word, 0, &mut ctx); // CPAR src
        dma1.write(0x14, AccessWidth::Word, 16, &mut ctx); // CMAR dst
        dma1.write(
            0x08,
            AccessWidth::Word,
            (1 << 14) | (1 << 7) | (1 << 6) | (1 << 1) | 1, // MEM2MEM | MINC | PINC | TCIE | EN
            &mut ctx,
        );
    }
    assert_eq!(&mem.0[16..20], &[1, 2, 3, 4]);

    // DMA v2 M2M
    let mut mem2 = MemBuf(vec![0u8; 64]);
    mem2.0[0..4].copy_from_slice(&[5, 6, 7, 8]);
    let mut dma2 = Stm32DmaV2::new(
        "DMA2",
        "hclk",
        [Some(56), None, None, None, None, None, None, None],
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(3),
            &mut stop,
            Some(&mut mem2),
        );
        dma2.write(0x14, AccessWidth::Word, 4, &mut ctx); // S0NDTR
        dma2.write(0x18, AccessWidth::Word, 0, &mut ctx); // S0PAR src
        dma2.write(0x1C, AccessWidth::Word, 32, &mut ctx); // S0M0AR dst
        dma2.write(
            0x10,
            AccessWidth::Word,
            (2 << 6) | (1 << 10) | (1 << 9) | (1 << 4) | 1, // M2M | MINC | PINC | TCIE | EN
            &mut ctx,
        );
    }
    assert_eq!(&mem2.0[32..36], &[5, 6, 7, 8]);
}

#[test]
fn dwt_cyccnt_and_pwr_g4_defaults() {
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    let mut dwt = rsemu_ip_stm32::DwtMmio::new();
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
        assert_eq!(dwt.read(0x04, AccessWidth::Word, &mut ctx), 0);
        dwt.write(0x00, AccessWidth::Word, 1, &mut ctx); // CYCCNTENA
    }
    {
        let mut ctx = SimContext::new(
            ms_to_ps(1),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(dwt.read(0x04, AccessWidth::Word, &mut ctx), 16_000);
        dwt.write(0x00, AccessWidth::Word, 0, &mut ctx); // disable freezes CYCCNT
    }
    {
        let mut ctx = SimContext::new(
            ms_to_ps(2),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(dwt.read(0x04, AccessWidth::Word, &mut ctx), 16_000);
    }

    // STM32G4 PWR reset defaults: CR1=0x200 (VOS=Range1), CR5=0x100 (R1MODE=1)
    let mut pwr = rsemu_ip_stm32::Stm32Pwr::new("PWR", 0x14);
    let mut ctx = SimContext::new(
        0,
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(1),
        &mut stop,
        None,
    );
    assert_eq!(pwr.read(0x00, AccessWidth::Word, &mut ctx), 0x0000_0200);
    assert_eq!(pwr.read(0x80, AccessWidth::Word, &mut ctx), 0x0000_0100);
    assert_eq!(pwr.read(0x14, AccessWidth::Word, &mut ctx), 0);
}

#[test]
fn usart_v1_zero_byte_rx_tc_latch_and_poll_external() {
    let tx = Arc::new(Mutex::new(Vec::new()));
    let rx = Arc::new(Mutex::new(VecDeque::from([0x00u8, 0x5Au8])));
    let mut u1 = Stm32UsartV1::new(
        "USART1",
        "pclk2",
        Some(37),
        Some(Box::new(BufUart { tx, rx: rx.clone() })),
    );
    let state = ArmNvicState::shared(0x410F_C241);
    let mut intc = ArmNvicController::new(state.clone());
    let mut nvic = rsemu_ip_stm32::NvicMmio::new(state);
    let mut clocks = ClockTree::new();
    clocks.set_hz("pclk2", 16_000_000);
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
        nvic.write(0x04, AccessWidth::Word, 1 << (37 - 32), &mut ctx); // enable IRQ 37
        // Clearing SR.TC while idle must NOT immediately re-set TC=1 on next SR read.
        u1.write(0x00, AccessWidth::Word, !(1 << 6), &mut ctx);
        assert_eq!(u1.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 6), 0);
        // 0x00 byte must assert RXNE and be returned cleanly!
        assert_ne!(u1.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 5), 0);
        assert_eq!(u1.read(0x04, AccessWidth::Byte, &mut ctx), 0x00);
        // Enable RXNEIE and test poll_external latching 0x5A + raising IRQ 37.
        rx.lock().unwrap().clear();
        u1.write(0x0C, AccessWidth::Word, 1 << 5, &mut ctx);
    }
    assert!(intc.next_pending().is_none());
    rx.lock().unwrap().push_back(0x00);
    {
        let mut ctx = SimContext::new(
            100,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        u1.poll_external(&mut ctx);
        assert_ne!(u1.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 5), 0);
        assert_eq!(u1.read(0x04, AccessWidth::Byte, &mut ctx), 0x00);
    }
    assert!(stop);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(37 + 16));
}

#[test]
fn i2c_v1_multibyte_and_single_byte_read() {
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

    let stops = Arc::new(Mutex::new(0u32));
    let mut i2c = Stm32I2cV1::new(
        "I2C1",
        "pclk1",
        None,
        Some(Box::new(SeqI2c {
            data: VecDeque::from([0x11, 0x22, 0x33, 0x44]),
            stops: stops.clone(),
        })),
    );
    let mut clocks = ClockTree::new();
    clocks.set_hz("pclk1", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    let mut t = 0u64;
    let mut got = Vec::new();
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
        i2c.write(0x1C, AccessWidth::Word, 80, &mut ctx); // 100kHz @ 16MHz
        i2c.write(0x00, AccessWidth::Word, (1 << 10) | (1 << 8), &mut ctx); // ACK | START
        i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
        let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx); // clear ADDR
        assert_ne!(i2c.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 6), 0); // RXNE byte 0
        got.push(i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8);
        // Immediately after DR read, RXNE must be 0 until byte_time_ps elapses.
        assert_eq!(i2c.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 6), 0);
    }
    t += ms_to_ps(1);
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
        assert_ne!(i2c.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 6), 0); // RXNE byte 1
        assert_ne!(i2c.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 2), 0); // BTF
        got.push(i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8);
    }
    t += ms_to_ps(1);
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
        assert_ne!(i2c.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 6), 0); // RXNE byte 2
        // Clear ACK, set STOP before reading final byte.
        i2c.write(0x00, AccessWidth::Word, 1 << 9, &mut ctx);
        got.push(i2c.read(0x10, AccessWidth::Byte, &mut ctx) as u8);
    }
    assert_eq!(got, vec![0x11, 0x22, 0x33]);
    assert_eq!(*stops.lock().unwrap(), 1);

    // 1-byte read: ACK=0, STOP=1 right after ADDR clear, then read DR.
    let single;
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
        i2c.write(0x00, AccessWidth::Word, 1 << 8, &mut ctx); // START (ACK=0)
        i2c.write(0x10, AccessWidth::Byte, (0x50 << 1) | 1, &mut ctx);
        let _ = i2c.read(0x18, AccessWidth::Word, &mut ctx); // clear ADDR
        i2c.write(0x00, AccessWidth::Word, 1 << 9, &mut ctx); // STOP before reading DR
        assert_ne!(i2c.read(0x14, AccessWidth::Word, &mut ctx) & (1 << 6), 0); // RXNE still set!
        single = i2c.read(0x10, AccessWidth::Byte, &mut ctx);
    }
    assert_eq!(single, 0x44);
    assert_eq!(*stops.lock().unwrap(), 2);
}

#[test]
fn adc_f1_f4_g4_variants_and_lazy_polling() {
    use rsemu_ip_stm32::{AdcVariant, Stm32Adc};

    let mut clocks = ClockTree::new();
    clocks.set_hz("pclk2", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    // F1: CAL/RSTCAL self-clear, SWSTART bit 22, 2-channel scan, lazy polling.
    let mut f1 = Stm32Adc::new_with_variant("ADC1", "pclk2", Some(18), None, AdcVariant::F1);
    let h1 = f1.input_handle();
    h1.set_channel(1, 1000);
    h1.set_channel(5, 2500);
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
        f1.write(
            0x08,
            AccessWidth::Word,
            (1 << 0) | (1 << 2) | (1 << 3),
            &mut ctx,
        );
        assert_eq!(
            f1.read(0x08, AccessWidth::Word, &mut ctx) & ((1 << 2) | (1 << 3)),
            0
        );
        f1.write(0x2C, AccessWidth::Word, 1 << 20, &mut ctx); // L=1 -> 2 conversions
        f1.write(0x34, AccessWidth::Word, 1 | (5 << 5), &mut ctx); // SQ1=1, SQ2=5
        f1.write(0x08, AccessWidth::Word, (1 << 0) | (1 << 22), &mut ctx); // SWSTART bit 22
    }
    assert!(sched.next_fire_time().is_none()); // polling mode must be lazy!
    {
        let mut ctx = SimContext::new(
            ms_to_ps(1),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_ne!(f1.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 1), 0); // EOC
        assert_eq!(f1.read(0x4C, AccessWidth::Word, &mut ctx), 1000);
    }
    {
        let mut ctx = SimContext::new(
            ms_to_ps(2),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_ne!(f1.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 1), 0);
        assert_eq!(f1.read(0x4C, AccessWidth::Word, &mut ctx), 2500);
    }

    // G4 (ADCv3): ADCAL self-clears, ADEN->ADRDY, ADSTART, DR@0x40, EOS, W1C ISR.
    let mut g4 = Stm32Adc::new_with_variant("ADC1", "pclk2", Some(18), None, AdcVariant::G4);
    let hg4 = g4.input_handle();
    hg4.set_channel(3, 3333);
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        g4.write(0x08, AccessWidth::Word, 1 << 31, &mut ctx); // ADCAL
        assert_eq!(g4.read(0x08, AccessWidth::Word, &mut ctx) & (1 << 31), 0);
        g4.write(0x08, AccessWidth::Word, 1 << 0, &mut ctx); // ADEN
        assert_ne!(g4.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 0), 0); // ADRDY
        g4.write(0x30, AccessWidth::Word, 3 << 6, &mut ctx); // L=0, SQ1=3
        g4.write(0x08, AccessWidth::Word, (1 << 0) | (1 << 2), &mut ctx); // ADEN | ADSTART
    }
    assert!(sched.next_fire_time().is_none());
    {
        let mut ctx = SimContext::new(
            ms_to_ps(1),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        let isr = g4.read(0x00, AccessWidth::Word, &mut ctx);
        assert_ne!(isr & (1 << 2), 0); // EOC
        assert_ne!(isr & (1 << 3), 0); // EOS
        assert_eq!(g4.read(0x40, AccessWidth::Word, &mut ctx), 3333); // DR @ 0x40
        assert_eq!(g4.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 2), 0); // EOC cleared
        g4.write(0x00, AccessWidth::Word, 1 << 3, &mut ctx); // W1C EOS
        assert_eq!(g4.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 3), 0);
    }
}

#[test]
fn dma_m2p_p2m_fixed_src_and_circ_via_address_space() {
    use rsemu_core::{AddressSpace, DispatchEnv, MemorySegment};
    use rsemu_ip_stm32::{AdcVariant, Stm32Adc};

    let mut space = AddressSpace::new();
    space.add_segment(MemorySegment::new("ram", 0x2000_0000, 0x1000, true, false));
    space.load_bytes(0x2000_0000, b"HI!").unwrap();

    let tx = Arc::new(Mutex::new(Vec::new()));
    let usart = Stm32UsartV1::new(
        "USART1",
        "pclk2",
        None,
        Some(Box::new(BufUart {
            tx: tx.clone(),
            rx: Arc::new(Mutex::new(VecDeque::new())),
        })),
    );
    let adc = Stm32Adc::new_with_variant("ADC1", "pclk2", None, None, AdcVariant::F4);
    adc.input_handle().set_channel(0, 0x0ABC);

    space.register_peripheral(0x4001_1000, 0x400, Box::new(usart));
    space.register_peripheral(0x4001_2000, 0x400, Box::new(adc));
    space.register_peripheral(
        0x4002_6400,
        0x400,
        Box::new(Stm32DmaV2::new("DMA2", "hclk", [None; 8])),
    );

    let mut clocks = ClockTree::new();
    clocks.set_hz("hclk", 16_000_000);
    clocks.set_hz("pclk2", 16_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;
    let mut env = DispatchEnv {
        now_ps: 0,
        clocks: &mut clocks,
        scheduler: &mut sched,
        intc: &mut intc,
        stop_requested: &mut stop,
        dma_override: None,
    };

    // M2P: RAM 0x2000_0000 -> USART1.DR 0x4001_1004 (MINC=1, PINC=0, byte, count=3)
    // Enable DMA stream first while USART1.CR3.DMAT=0: no bytes may transfer before DRQ.
    space
        .write(0x4002_6400 + 0x14, AccessWidth::Word, 3, &mut env)
        .unwrap();
    space
        .write(0x4002_6400 + 0x18, AccessWidth::Word, 0x4001_1004, &mut env)
        .unwrap();
    space
        .write(0x4002_6400 + 0x1C, AccessWidth::Word, 0x2000_0000, &mut env)
        .unwrap();
    space
        .write(
            0x4002_6400 + 0x10,
            AccessWidth::Word,
            (1 << 6) | (1 << 10) | 1, // DIR=M2P | MINC | EN
            &mut env,
        )
        .unwrap();
    assert!(tx.lock().unwrap().is_empty());

    // Now enable USART1.CR3.DMAT (bit 7): TX DRQ drives all 3 bytes over frame time.
    space
        .write(0x4001_1000 + 0x14, AccessWidth::Word, 1 << 7, &mut env)
        .unwrap();
    for _ in 0..8 {
        if tx.lock().unwrap().len() == 3 {
            break;
        }
        let Some(ev) = env.scheduler.pop_due(ms_to_ps(10)) else {
            break;
        };
        env.now_ps = ev.fire_at_ps;
        space.dispatch_event(ev.target, ev.tag, &mut env);
    }
    assert_eq!(*tx.lock().unwrap(), b"HI!");

    // Arm P2M ADC1.DR -> RAM 0x2000_0100 (CIRC=1, count=2) before ADC1 starts: must not read 0.
    space
        .write(0x4002_6400 + 0x2C, AccessWidth::Word, 2, &mut env)
        .unwrap(); // S1NDTR
    space
        .write(0x4002_6400 + 0x30, AccessWidth::Word, 0x4001_204C, &mut env)
        .unwrap(); // S1PAR=ADC1.DR
    space
        .write(0x4002_6400 + 0x34, AccessWidth::Word, 0x2000_0100, &mut env)
        .unwrap(); // S1M0AR
    space
        .write(
            0x4002_6400 + 0x28,
            AccessWidth::Word,
            (1 << 8) | (1 << 10) | (1 << 11) | (1 << 13) | 1, // CIRC | MINC | PSIZE=16b | MSIZE=16b | EN
            &mut env,
        )
        .unwrap();
    assert_eq!(
        space
            .read(0x2000_0100, AccessWidth::HalfWord, &mut env)
            .unwrap(),
        0
    );

    // Enable ADC1 DMA + CONT and trigger SWSTART: EOC DRQs transfer 2 samples and reload NDTR=2.
    space
        .write(
            0x4001_2000 + 0x08,
            AccessWidth::Word,
            (1 << 30) | (1 << 8) | (1 << 1) | 1, // SWSTART | DMA | CONT | ADON
            &mut env,
        )
        .unwrap();
    let mut adc_events = 0;
    while adc_events < 2 {
        let ev = env
            .scheduler
            .pop_due(ms_to_ps(10))
            .expect("expected ADC EOC event");
        env.now_ps = ev.fire_at_ps;
        space.dispatch_event(ev.target, ev.tag, &mut env);
        if ev.target.0 == 1 {
            adc_events += 1;
        }
    }
    assert_eq!(
        space
            .read(0x2000_0100, AccessWidth::HalfWord, &mut env)
            .unwrap(),
        0x0ABC
    );
    assert_eq!(
        space
            .read(0x2000_0102, AccessWidth::HalfWord, &mut env)
            .unwrap(),
        0x0ABC
    );
    assert_eq!(
        space
            .read(0x4002_6400 + 0x2C, AccessWidth::Word, &mut env)
            .unwrap(),
        2
    );
    assert_ne!(
        space
            .read(0x4002_6400 + 0x28, AccessWidth::Word, &mut env)
            .unwrap()
            & 1,
        0
    );
}

#[test]
fn gpio_exti_edge_poll_external() {
    use rsemu_ip_stm32::{Stm32Exti, Stm32GpioV1, Stm32GpioV2};

    let state = ArmNvicState::shared(0x410F_C241);
    let mut intc = ArmNvicController::new(state.clone());
    let mut nvic = rsemu_ip_stm32::NvicMmio::new(state);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;

    let mut exti = Stm32Exti::new("EXTI", Stm32Exti::default_line_irqs());
    let mut gpio2 = Stm32GpioV2::new("GPIOA", 'A');
    gpio2.attach_exti(exti.handle());
    let in2 = gpio2.input_handle();

    let mut gpio1 = Stm32GpioV1::new("GPIOA_F1", 'A');
    gpio1.attach_exti(exti.handle());
    let in1 = gpio1.input_handle();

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
        nvic.write(0x00, AccessWidth::Word, (1 << 6) | (1 << 7), &mut ctx); // EXTI0=IRQ6, EXTI1=IRQ7
        exti.write(0x00, AccessWidth::Word, (1 << 0) | (1 << 1), &mut ctx); // IMR0, IMR1
        exti.write(0x08, AccessWidth::Word, (1 << 0) | (1 << 1), &mut ctx); // RTSR0, RTSR1
    }
    in2.set_pin(0, true);
    {
        let mut ctx = SimContext::new(
            10,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        gpio2.poll_external(&mut ctx);
    }
    assert_eq!(intc.next_pending().map(|p| p.number), Some(6 + 16));
    intc.acknowledge(6 + 16);

    in1.set_pin(1, true);
    {
        let mut ctx = SimContext::new(
            20,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(2),
            &mut stop,
            None,
        );
        gpio1.poll_external(&mut ctx);
    }
    assert_eq!(intc.next_pending().map(|p| p.number), Some(7 + 16));
}

#[test]
fn dma_v1_circular_defers_until_tc_acked_and_level_reasserts_irq() {
    let state = ArmNvicState::shared(0x410F_C231);
    let mut intc = ArmNvicController::new(state.clone());
    let mut nvic = rsemu_ip_stm32::NvicMmio::new(state);
    let mut clocks = ClockTree::new();
    clocks.set_hz("hclk", 72_000_000);
    let mut sched = EventScheduler::new();
    let mut stop = false;
    let mut mem = MemBuf(vec![0u8; 64]);
    mem.0[0..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

    let mut dma = Stm32DmaV1::new(
        "DMA1",
        "hclk",
        [Some(11), None, None, None, None, None, None],
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        nvic.write(0x00, AccessWidth::Word, 1 << 11, &mut ctx);
        dma.write(0x0C, AccessWidth::Word, 2, &mut ctx); // CNDTR=2 words
        dma.write(0x10, AccessWidth::Word, 0, &mut ctx); // CPAR
        dma.write(0x14, AccessWidth::Word, 32, &mut ctx); // CMAR
        // M2M | MINC | PINC | PSIZE=32 | MSIZE=32 | CIRC | HTIE | TCIE | EN
        dma.write(
            0x08,
            AccessWidth::Word,
            (1 << 14)
                | (1 << 10)
                | (1 << 8)
                | (1 << 7)
                | (1 << 6)
                | (1 << 5)
                | (1 << 2)
                | (1 << 1)
                | 1,
            &mut ctx,
        );
    }

    // Fire HT then TC without clearing IFCR yet.
    let ev_ht = sched.pop_due(ms_to_ps(1)).unwrap();
    let ev_tc = sched.pop_due(ms_to_ps(1)).unwrap();
    {
        let mut ctx = SimContext::new(
            ev_ht.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        dma.on_event(ev_ht.tag, &mut ctx);
    }
    intc.acknowledge(11 + 16);
    {
        let mut ctx = SimContext::new(
            ev_tc.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        dma.on_event(ev_tc.tag, &mut ctx);
    }
    intc.complete(11 + 16);
    // Round 2 must NOT have scheduled HT/TC before TCIF is acknowledged!
    assert!(sched.next_fire_time().is_none());

    // Clearing HTIF must keep IRQ 11 asserted because TCIF && TCIE is still active.
    intc.acknowledge(11 + 16);
    {
        let mut ctx = SimContext::new(
            ev_tc.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        dma.write(0x04, AccessWidth::Word, 1 << 2, &mut ctx); // CHTIF1
    }
    intc.complete(11 + 16);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(11 + 16));
    assert!(sched.next_fire_time().is_none());

    // Clearing TCIF resumes circular round 2 and lowers IRQ 11.
    intc.acknowledge(11 + 16);
    {
        let mut ctx = SimContext::new(
            ev_tc.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        dma.write(0x04, AccessWidth::Word, 1 << 1, &mut ctx); // CTCIF1
    }
    intc.complete(11 + 16);
    assert!(intc.next_pending().is_none());
    assert!(sched.next_fire_time().is_some());

    // Clearing EN cancels scheduled round 2 HT/TC events.
    {
        let mut ctx = SimContext::new(
            ev_tc.fire_at_ps,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        dma.write(0x08, AccessWidth::Word, 0, &mut ctx);
    }
    assert!(sched.next_fire_time().is_none());
}

#[test]
fn dma_v2_en_clear_cancels_scheduled_events_and_lowers_irq() {
    let state = ArmNvicState::shared(0x410F_C241);
    let mut intc = ArmNvicController::new(state.clone());
    let mut nvic = rsemu_ip_stm32::NvicMmio::new(state);
    let mut clocks = ClockTree::new();
    clocks.set_hz("hclk", 168_000_000);
    let mut sched = EventScheduler::new();
    let mut stop = false;
    let mut mem = MemBuf(vec![0u8; 64]);
    mem.0[0..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

    let mut dma = Stm32DmaV2::new(
        "DMA2",
        "hclk",
        [Some(56), None, None, None, None, None, None, None],
    );
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        nvic.write(0x04, AccessWidth::Word, 1 << (56 - 32), &mut ctx);
        dma.write(0x14, AccessWidth::Word, 8, &mut ctx); // S0NDTR
        dma.write(0x18, AccessWidth::Word, 0, &mut ctx); // S0PAR
        dma.write(0x1C, AccessWidth::Word, 32, &mut ctx); // S0M0AR
        // M2M | MINC | PINC | CIRC | TCIE | HTIE | EN
        dma.write(
            0x10,
            AccessWidth::Word,
            (2 << 6) | (1 << 10) | (1 << 9) | (1 << 8) | (1 << 4) | (1 << 3) | 1,
            &mut ctx,
        );
    }
    assert!(sched.next_fire_time().is_some());
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut mem),
        );
        dma.write(0x10, AccessWidth::Word, 0, &mut ctx); // EN=0
    }
    assert!(sched.next_fire_time().is_none());
}

#[test]
fn spi16_full_duplex_dma_drq_gating_v1_and_v2() {
    use rsemu_core::{AddressSpace, DispatchEnv, MemorySegment};

    let mut space = AddressSpace::new();
    space.add_segment(MemorySegment::new("ram", 0x2000_0000, 0x1000, true, false));
    space
        .load_bytes(0x2000_0000, &[0x34, 0x12, 0x5A, 0xA5])
        .unwrap();

    let spi = Stm32SpiV1::new("SPI1", "pclk2", None, Some(Box::new(XorSpi(0xFF))));
    space.register_peripheral(0x4001_3000, 0x400, Box::new(spi));
    space.register_peripheral(
        0x4002_6400,
        0x400,
        Box::new(Stm32DmaV2::new("DMA2", "hclk", [None; 8])),
    );

    let mut clocks = ClockTree::new();
    clocks.set_hz("hclk", 168_000_000);
    clocks.set_hz("pclk2", 84_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;
    let mut env = DispatchEnv {
        now_ps: 0,
        clocks: &mut clocks,
        scheduler: &mut sched,
        intc: &mut intc,
        stop_requested: &mut stop,
        dma_override: None,
    };

    // Configure SPI1 16-bit master (SPE=0, RXDMAEN=0, TXDMAEN=0).
    space
        .write(
            0x4001_3000,
            AccessWidth::Word,
            (1 << 11) | (3 << 3) | (1 << 2),
            &mut env,
        )
        .unwrap();
    // Arm RX stream (S0) and TX stream (S3) BEFORE enabling SPI DRQ bits.
    space
        .write(0x4002_6400 + 0x14, AccessWidth::Word, 2, &mut env)
        .unwrap();
    space
        .write(0x4002_6400 + 0x18, AccessWidth::Word, 0x4001_300C, &mut env)
        .unwrap();
    space
        .write(0x4002_6400 + 0x1C, AccessWidth::Word, 0x2000_0100, &mut env)
        .unwrap();
    space
        .write(
            0x4002_6400 + 0x10,
            AccessWidth::Word,
            (2 << 16) | (1 << 13) | (1 << 11) | (1 << 10) | 1, // PL=HIGH | 16b | MINC | EN
            &mut env,
        )
        .unwrap();
    space
        .write(0x4002_6400 + 0x5C, AccessWidth::Word, 2, &mut env)
        .unwrap();
    space
        .write(0x4002_6400 + 0x60, AccessWidth::Word, 0x4001_300C, &mut env)
        .unwrap();
    space
        .write(0x4002_6400 + 0x64, AccessWidth::Word, 0x2000_0000, &mut env)
        .unwrap();
    space
        .write(
            0x4002_6400 + 0x58,
            AccessWidth::Word,
            (1 << 16) | (1 << 13) | (1 << 11) | (1 << 10) | (1 << 6) | 1, // PL=MED | 16b | MINC | M2P | EN
            &mut env,
        )
        .unwrap();

    // Nothing must have transferred yet!
    assert_eq!(
        space
            .read(0x2000_0100, AccessWidth::HalfWord, &mut env)
            .unwrap(),
        0
    );

    // Enable SPI1 RXDMAEN + TXDMAEN + SPE.
    space
        .write(0x4001_3000 + 0x04, AccessWidth::Word, 0x3, &mut env)
        .unwrap();
    space
        .write(
            0x4001_3000,
            AccessWidth::Word,
            (1 << 11) | (1 << 6) | (3 << 3) | (1 << 2),
            &mut env,
        )
        .unwrap();
    for _ in 0..4 {
        let Some(ev) = env.scheduler.pop_due(ms_to_ps(1)) else {
            break;
        };
        env.now_ps = ev.fire_at_ps;
        space.dispatch_event(ev.target, ev.tag, &mut env);
    }
    assert_eq!(
        space
            .read(0x2000_0100, AccessWidth::HalfWord, &mut env)
            .unwrap(),
        0xEDCB
    );
    assert_eq!(
        space
            .read(0x2000_0102, AccessWidth::HalfWord, &mut env)
            .unwrap(),
        0x5AA5
    );
}
