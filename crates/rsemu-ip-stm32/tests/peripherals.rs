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
        dma1.write(0x08, AccessWidth::Word, (1 << 14) | (1 << 1) | 1, &mut ctx); // MEM2MEM | TCIE | EN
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
        dma2.write(0x10, AccessWidth::Word, (2 << 6) | (1 << 4) | 1, &mut ctx); // M2M | TCIE | EN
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
