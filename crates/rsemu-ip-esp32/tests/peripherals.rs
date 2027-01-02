use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, ClockTree, EventScheduler, I2cSlave, InterruptController, MmioPeripheral,
    NullInterruptController, PeriphId, SimContext, SpiSlave, UartDevice, ms_to_ps,
};

use rsemu_ip_esp32::{
    Esp32C3Gpio, Esp32C3I2c, Esp32C3IntController, Esp32C3IntMatrixMmio, Esp32C3IntMatrixState,
    Esp32C3Spi, Esp32C3Systimer, Esp32C3Timg, Esp32C3Uart, Esp32Extmem, ExtmemVariant,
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
    bytes: Arc<Mutex<Vec<u8>>>,
}
impl I2cSlave for RecordI2c {
    fn address(&mut self, addr7: u8, _read: bool) -> bool {
        addr7 == 0x3C
    }
    fn write_byte(&mut self, data: u8) {
        self.bytes.lock().unwrap().push(data);
    }
    fn read_byte(&mut self) -> u8 {
        0x7E
    }
    fn stop(&mut self) {}
    fn reset(&mut self) {}
}

#[test]
fn int_matrix_routes_source_by_priority_and_threshold() {
    let state = Esp32C3IntMatrixState::shared();
    let mut intc = Esp32C3IntController::new(state.clone());
    let mut mmio = Esp32C3IntMatrixMmio::new("INT_MATRIX", state);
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
        // Map source 37 (SYSTIMER0) to CPU line 5, enable line 5, prio 4 (0x128), thresh 2, PRI_31=11 (0x190)
        mmio.write(37 * 4, AccessWidth::Word, 5, &mut ctx);
        mmio.write(0x104, AccessWidth::Word, 1 << 5, &mut ctx);
        mmio.write(0x118 + 4 * 4, AccessWidth::Word, 4, &mut ctx);
        mmio.write(0x190, AccessWidth::Word, 11, &mut ctx);
        mmio.write(0x194, AccessWidth::Word, 2, &mut ctx);
        assert_eq!(mmio.read(0x128, AccessWidth::Word, &mut ctx), 4);
        assert_eq!(mmio.read(0x190, AccessWidth::Word, &mut ctx), 11);
    }
    intc.raise_irq(37);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(5));
    assert!(intc.has_wake_event());
    // Raising threshold above line 5 priority must mask pending & wake event.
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
        mmio.write(0x194, AccessWidth::Word, 6, &mut ctx);
    }
    assert!(intc.next_pending().is_none());
    assert!(!intc.has_wake_event());
}

#[test]
fn uart_fifo_and_lazy_baud_timing() {
    let tx = Arc::new(Mutex::new(Vec::new()));
    let rx = Arc::new(Mutex::new(VecDeque::from(*b"R")));
    let mut uart = Esp32C3Uart::new(
        "UART0",
        "apb",
        Some(21),
        Some(Box::new(BufUart { tx: tx.clone(), rx })),
    );
    let mut clocks = ClockTree::new();
    clocks.set_hz("apb", 80_000_000);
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
        uart.write(0x00, AccessWidth::Word, b'A' as u32, &mut ctx);
        assert_eq!(uart.read(0x04, AccessWidth::Word, &mut ctx) & (1 << 14), 0); // TX_DONE not yet
        assert_eq!(uart.read(0x00, AccessWidth::Word, &mut ctx), b'R' as u32);
    }
    assert!(sched.next_fire_time().is_none());
    let mut ctx_after = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    assert_ne!(
        uart.read(0x04, AccessWidth::Word, &mut ctx_after) & (1 << 14),
        0
    );
    assert_eq!(*tx.lock().unwrap(), vec![b'A']);
}

#[test]
fn gpio_w1ts_w1tc_and_input_injection() {
    let mut gpio = Esp32C3Gpio::new("GPIO", Some(16));
    let input = gpio.input_handle();
    input.set_pin(3, true);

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

    gpio.write(0x24, AccessWidth::Word, 1 << 8, &mut ctx); // ENABLE_W1TS pin 8
    gpio.write(0x08, AccessWidth::Word, 1 << 8, &mut ctx); // OUT_W1TS pin 8
    let inp = gpio.read(0x3C, AccessWidth::Word, &mut ctx);
    assert_ne!(inp & (1 << 8), 0);
    assert_ne!(inp & (1 << 3), 0);
    gpio.write(0x0C, AccessWidth::Word, 1 << 8, &mut ctx); // OUT_W1TC pin 8
    assert_eq!(gpio.read(0x3C, AccessWidth::Word, &mut ctx) & (1 << 8), 0);
}

#[test]
fn systimer_comp_load_work_en_periodic_and_unit_load_isolation() {
    let state = Esp32C3IntMatrixState::shared();
    let mut intc = Esp32C3IntController::new(state);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;
    let mut st = Esp32C3Systimer::new("SYSTIMER", [Some(57), Some(58), Some(59)]);

    // Follow esp-hal Alarm0 sequence:
    // 1. enable_auto_reload(true)
    // 2. load_value(1ms): set period, COMP0_LOAD (0x50), toggle PERIOD_MODE 0 -> 1
    // 3. enable_interrupt(true)
    // 4. UNIT0_LOAD (0x5C) / UNIT1_LOAD (0x60) must NOT arm TARGET1/2
    // 5. start(): CONF.TARGET0_WORK_EN = 1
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
        st.write(0x34, AccessWidth::Word, 1 << 30, &mut ctx);
        st.write(0x34, AccessWidth::Word, (1 << 30) | 16_000, &mut ctx);
        st.write(0x50, AccessWidth::Word, 1, &mut ctx); // COMP0_LOAD
        st.write(0x34, AccessWidth::Word, 16_000, &mut ctx); // toggle PERIOD_MODE 0
        st.write(0x34, AccessWidth::Word, (1 << 30) | 16_000, &mut ctx); // toggle PERIOD_MODE 1
        st.write(0x64, AccessWidth::Word, 1, &mut ctx); // INT_ENA target0
        st.write(0x5C, AccessWidth::Word, 1, &mut ctx); // UNIT0_LOAD (must not arm TARGET1)
        st.write(0x60, AccessWidth::Word, 1, &mut ctx); // UNIT1_LOAD (must not arm TARGET2)
    }
    assert!(
        sched.next_fire_time().is_none(),
        "TARGET0 must not fire before TARGET0_WORK_EN is set"
    );

    // Enable TARGET0_WORK_EN and verify first periodic alarm at 1ms.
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
        st.write(0x00, AccessWidth::Word, (1 << 31) | (1 << 24), &mut ctx);
    }
    let ev1 = sched
        .pop_due(ms_to_ps(1))
        .expect("expected first TARGET0 alarm at 1ms");
    assert_eq!(ev1.fire_at_ps, ms_to_ps(1));
    assert_eq!(ev1.tag, 10);

    // Deliver event: sets INT_RAW, re-arms for 2ms, and ISR clears INT_CLR.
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
        st.on_event(ev1.tag, &mut ctx);
        assert_eq!(st.read(0x68, AccessWidth::Word, &mut ctx), 1);
        assert_eq!(st.read(0x70, AccessWidth::Word, &mut ctx), 1);
        st.write(0x6C, AccessWidth::Word, 1, &mut ctx); // INT_CLR
        assert_eq!(st.read(0x68, AccessWidth::Word, &mut ctx), 0);
    }
    assert_eq!(sched.next_fire_time(), Some(ms_to_ps(2)));

    // Clearing TARGET0_WORK_EN cancels the pending periodic event.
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
        st.write(0x00, AccessWidth::Word, 1 << 31, &mut ctx);
    }
    assert!(sched.next_fire_time().is_none());

    // Re-enabling TARGET0_WORK_EN re-arms cleanly using retained target state.
    {
        let mut ctx = SimContext::new(
            ms_to_ps(5),
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        st.write(0x00, AccessWidth::Word, (1 << 31) | (1 << 24), &mut ctx);
    }
    assert_eq!(sched.next_fire_time(), Some(ms_to_ps(6)));
}

#[test]
fn systimer_and_timg_alarms_and_wdt_protect() {
    let mut clocks = ClockTree::new();
    clocks.set_hz("apb", 80_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    let mut st = Esp32C3Systimer::new("SYSTIMER", [Some(37), None, None]);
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
        st.write(0x34, AccessWidth::Word, (1 << 30) | 16_000, &mut ctx); // periodic 1ms @ 16MHz
        st.write(0x64, AccessWidth::Word, 1, &mut ctx); // INT_ENA target0
        st.write(0x50, AccessWidth::Word, 1, &mut ctx); // COMP0_LOAD (0x50)
        st.write(0x00, AccessWidth::Word, (1 << 31) | (1 << 24), &mut ctx); // TARGET0_WORK_EN
    }
    let ev = sched
        .pop_due(ms_to_ps(1))
        .expect("expected systimer alarm at 1ms");
    assert_eq!(ev.fire_at_ps, ms_to_ps(1));

    let mut timg = Esp32C3Timg::new("TIMG0", "apb", Some(32));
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
        // WDT write blocked without key
        timg.write(0x48, AccessWidth::Word, 0x1234, &mut ctx);
        assert_eq!(timg.read(0x48, AccessWidth::Word, &mut ctx), 0);
        // Unlocked with 0x50D8_3AA1
        timg.write(0x64, AccessWidth::Word, 0x50D8_3AA1, &mut ctx);
        timg.write(0x48, AccessWidth::Word, 0x1234, &mut ctx);
        assert_eq!(timg.read(0x48, AccessWidth::Word, &mut ctx), 0x1234);
    }
}

#[test]
fn spi_and_i2c_master_transactions() {
    let mut clocks = ClockTree::new();
    clocks.set_hz("apb", 80_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;

    let mut spi = Esp32C3Spi::new("SPI2", "apb", Some(19), Some(Box::new(XorSpi(0xFF))));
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
        spi.write(0x1C, AccessWidth::Word, 7, &mut ctx); // 8 bits
        spi.write(0x98, AccessWidth::Word, 0xAA, &mut ctx); // W0
        spi.write(0x00, AccessWidth::Word, 1 << 24, &mut ctx); // CMD.USR
    }
    let mut ctx_after = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    assert_eq!(
        spi.read(0x98, AccessWidth::Word, &mut ctx_after) & 0xFF,
        0x55
    );

    let bytes = Arc::new(Mutex::new(Vec::new()));
    let mut i2c = Esp32C3I2c::new(
        "I2C0",
        Some(29),
        Some(Box::new(RecordI2c {
            bytes: bytes.clone(),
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
        i2c.write(0x1C, AccessWidth::Word, 0x3C << 1, &mut ctx);
        i2c.write(0x1C, AccessWidth::Word, 0x42, &mut ctx);
        i2c.write(0x58, AccessWidth::Word, 6 << 11, &mut ctx); // RSTART
        i2c.write(0x5C, AccessWidth::Word, (1 << 11) | 2, &mut ctx); // WRITE 2 bytes
        i2c.write(0x60, AccessWidth::Word, 2 << 11, &mut ctx); // STOP
        i2c.write(0x04, AccessWidth::Word, 1 << 5, &mut ctx); // TRANS_START
    }
    assert_eq!(*bytes.lock().unwrap(), vec![0x42]);
}

#[test]
fn plic_clic_pcr_lptimer_rom_and_rtccali() {
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 40_000_000);
    let mut sched = EventScheduler::new();
    let mut stop = false;

    // PLIC_MX
    let plic_state = rsemu_ip_esp32::Esp32PlicState::shared();
    let mut plic_intc = rsemu_ip_esp32::Esp32PlicController::new(plic_state.clone());
    let mut mtx = rsemu_ip_esp32::Esp32IntMtxMmio::new("INT_MATRIX", plic_state.clone());
    let mut plic = rsemu_ip_esp32::Esp32PlicMxMmio::new("PLIC_MX", plic_state);
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut plic_intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        mtx.write(40 * 4, AccessWidth::Word, 4, &mut ctx);
        plic.write(0x00, AccessWidth::Word, 1 << 4, &mut ctx);
        plic.write(0x10 + 4 * 4, AccessWidth::Word, 5, &mut ctx);
        plic.write(0x90, AccessWidth::Word, 3, &mut ctx);
    }
    plic_intc.raise_irq(40);
    assert_eq!(plic_intc.next_pending().map(|p| p.number), Some(4));

    // CLIC
    let clic_state = rsemu_ip_esp32::Esp32ClicState::shared();
    let mut clic_intc = rsemu_ip_esp32::Esp32ClicController::new(clic_state.clone());
    let mut cmtx = rsemu_ip_esp32::Esp32ClicIntMtxMmio::new("INT_MATRIX", clic_state.clone());
    let mut clic = rsemu_ip_esp32::Esp32ClicMmio::new("CLIC", clic_state);
    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut clic_intc,
            PeriphId(1),
            &mut stop,
            None,
        );
        cmtx.write(12 * 4, AccessWidth::Word, 20, &mut ctx);
        clic.write(0x1000 + 20 * 4 + 1, AccessWidth::Byte, 1, &mut ctx); // IE
        clic.write(0x1000 + 20 * 4 + 3, AccessWidth::Byte, 0xA0, &mut ctx); // CTL
    }
    clic_intc.raise_irq(12);
    assert_eq!(clic_intc.next_pending().map(|p| p.number), Some(20));

    // PCR + LP_TIMER + TIMG RTCCALICFG
    let mut null_intc = NullInterruptController;
    let mut pcr = rsemu_ip_esp32::Esp32Pcr::new("PCR", 0x110, 40);
    let mut lpt = rsemu_ip_esp32::Esp32LpTimer::new("LP_TIMER", 136_000);
    let mut timg = Esp32C3Timg::new("TIMG0", "apb", None);
    {
        let mut ctx = SimContext::new(
            ms_to_ps(10),
            &mut clocks,
            &mut sched,
            &mut null_intc,
            PeriphId(2),
            &mut stop,
            None,
        );
        assert_eq!(
            (pcr.read(0x110, AccessWidth::Word, &mut ctx) >> 24) & 0x7F,
            40
        );
        pcr.write(0x110, AccessWidth::Word, (40 << 24) | (1 << 16), &mut ctx); // SPLL
        assert_eq!(ctx.clock_hz("cpu"), 160_000_000);

        lpt.write(0x10, AccessWidth::Word, 1 << 31, &mut ctx); // UPDATE
        assert_eq!(lpt.read(0x14, AccessWidth::Word, &mut ctx), 1_360);

        timg.write(0x68, AccessWidth::Word, (1 << 31) | (100 << 16), &mut ctx);
        assert_ne!(timg.read(0x68, AccessWidth::Word, &mut ctx) & (1 << 15), 0);
        assert!(timg.read(0x6C, AccessWidth::Word, &mut ctx) > 0);
    }

    assert_eq!(
        rsemu_ip_esp32::encode_rom_stub("ret_zero").unwrap().len(),
        4
    );
    assert_eq!(rsemu_ip_esp32::encode_rom_stub("ret_one").unwrap().len(), 4);
    assert_eq!(
        rsemu_ip_esp32::encode_rom_stub("delay_us").unwrap().len(),
        16
    );
    for kind in [
        "udivmoddi4",
        "udivdi3",
        "umoddi3",
        "udivsi3",
        "umodsi3",
        "divsi3",
        "modsi3",
        "memset",
        "memcpy",
        "memmove",
        "memcmp",
    ] {
        assert!(!rsemu_ip_esp32::encode_rom_stub(kind).unwrap().is_empty());
    }

    // I2C_ANA_MST: CAL_DONE=1, BUSY=0
    let mut ana = rsemu_ip_esp32::Esp32I2cAnaMst::new("I2C_ANA_MST");
    let mut ctx = SimContext::new(
        0,
        &mut clocks,
        &mut sched,
        &mut null_intc,
        PeriphId(3),
        &mut stop,
        None,
    );
    assert_ne!(ana.read(0x18, AccessWidth::Word, &mut ctx) & (1 << 24), 0);
    ana.write(0x00, AccessWidth::Word, 1 << 25, &mut ctx);
    assert_eq!(ana.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 25), 0);

    // SPI2 CMD.UPDATE (bit 23) self-clears immediately
    let mut spi = Esp32C3Spi::new("SPI2", "apb", None, None);
    spi.write(0x00, AccessWidth::Word, 1 << 23, &mut ctx);
    assert_eq!(spi.read(0x00, AccessWidth::Word, &mut ctx) & (1 << 23), 0);

    // UART CLKDIV_FRAG (bits 23:20) must not inflate integer divider
    clocks.set_hz("apb", 40_000_000);
    let mut uart = Esp32C3Uart::new("UART0", "apb", None, None);
    let mut uctx = SimContext::new(
        0,
        &mut clocks,
        &mut sched,
        &mut null_intc,
        PeriphId(4),
        &mut stop,
        None,
    );
    uart.write(0x14, AccessWidth::Word, (3 << 20) | 347, &mut uctx); // 115200 @ 40MHz
    uart.write(0x00, AccessWidth::Word, b'X' as u32, &mut uctx);
    let mut uctx_later = SimContext::new(
        ms_to_ps(1),
        &mut clocks,
        &mut sched,
        &mut null_intc,
        PeriphId(4),
        &mut stop,
        None,
    );
    assert_ne!(
        uart.read(0x04, AccessWidth::Word, &mut uctx_later) & (1 << 14),
        0
    );

    // I2C0 SR.RESP_REC (bit 0): 0 on ACK, 1 on NACK per ESP32 TRM
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let mut i2c = Esp32C3I2c::new("I2C0", None, Some(Box::new(RecordI2c { bytes })));
    let mut ictx = SimContext::new(
        0,
        &mut clocks,
        &mut sched,
        &mut null_intc,
        PeriphId(5),
        &mut stop,
        None,
    );
    i2c.write(0x1C, AccessWidth::Word, 0x3C << 1, &mut ictx);
    i2c.write(0x58, AccessWidth::Word, 6 << 11, &mut ictx);
    i2c.write(0x5C, AccessWidth::Word, (1 << 11) | 1, &mut ictx);
    i2c.write(0x60, AccessWidth::Word, 2 << 11, &mut ictx);
    i2c.write(0x04, AccessWidth::Word, 1 << 5, &mut ictx);
    assert_eq!(i2c.read(0x08, AccessWidth::Word, &mut ictx) & 1, 1);
    i2c.write(0x1C, AccessWidth::Word, 0x55 << 1, &mut ictx);
    i2c.write(0x04, AccessWidth::Word, 1 << 5, &mut ictx);
    assert_eq!(i2c.read(0x08, AccessWidth::Word, &mut ictx) & 1, 0);
}

#[test]
fn esp32_i2c_fifo_rst_and_lazy_scl_timing() {
    let mut clocks = ClockTree::new();
    clocks.set_hz("apb", 40_000_000);
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let mut i2c = Esp32C3I2c::new("I2C0", Some(29), Some(Box::new(RecordI2c { bytes })));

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
        // Set SCL = 100+100 = 200 APB ticks @ 40MHz -> 200kHz -> 45us/byte.
        i2c.write(0x00, AccessWidth::Word, 100, &mut ctx);
        i2c.write(0x38, AccessWidth::Word, 100, &mut ctx);
        // Queue a byte, then TX_FIFO_RST clears it.
        i2c.write(0x1C, AccessWidth::Word, 0xAA, &mut ctx);
        assert_eq!(
            (i2c.read(0x08, AccessWidth::Word, &mut ctx) >> 18) & 0x1F,
            1
        );
        i2c.write(0x18, AccessWidth::Word, 1 << 13, &mut ctx);
        assert_eq!(
            (i2c.read(0x08, AccessWidth::Word, &mut ctx) >> 18) & 0x1F,
            0
        );

        i2c.write(0x1C, AccessWidth::Word, 0x3C << 1, &mut ctx);
        i2c.write(0x58, AccessWidth::Word, 6 << 11, &mut ctx);
        i2c.write(0x5C, AccessWidth::Word, (1 << 11) | 1, &mut ctx);
        i2c.write(0x60, AccessWidth::Word, 2 << 11, &mut ctx);
        i2c.write(0x04, AccessWidth::Word, 1 << 5, &mut ctx);
        // Immediately busy: COMMAND_DONE and INT_TRANS_COMPLETE are not yet asserted.
        assert_ne!(i2c.read(0x08, AccessWidth::Word, &mut ctx) & (1 << 4), 0);
        assert_eq!(i2c.read(0x60, AccessWidth::Word, &mut ctx) & (1 << 31), 0);
        assert_eq!(i2c.read(0x20, AccessWidth::Word, &mut ctx) & (1 << 7), 0);
    }
    assert!(sched.next_fire_time().is_none()); // lazy polling!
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
        assert_eq!(i2c.read(0x08, AccessWidth::Word, &mut ctx) & (1 << 4), 0);
        assert_ne!(i2c.read(0x60, AccessWidth::Word, &mut ctx) & (1 << 31), 0);
        assert_ne!(i2c.read(0x20, AccessWidth::Word, &mut ctx) & (1 << 7), 0);
    }
}

#[test]
fn esp32_gpio_bank1_and_poll_external_int() {
    let state = Esp32C3IntMatrixState::shared();
    let mut intc = Esp32C3IntController::new(state.clone());
    let mut mmio = Esp32C3IntMatrixMmio::new("INT_MATRIX", state);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;

    let mut gpio = Esp32C3Gpio::with_num_pins("GPIO", Some(16), 55);
    let input = gpio.input_handle();
    input.set_pin(40, true);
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
        // Map source 16 -> CPU line 3, enable line 3, prio 2.
        mmio.write(16 * 4, AccessWidth::Word, 3, &mut ctx);
        mmio.write(0x104, AccessWidth::Word, 1 << 3, &mut ctx);
        mmio.write(0x118 + 2 * 4, AccessWidth::Word, 2, &mut ctx);

        // Bank 1 pin 40 = bit 8 of bank 1.
        assert_ne!(gpio.read(0x40, AccessWidth::Word, &mut ctx) & (1 << 8), 0);
        gpio.write(0x30, AccessWidth::Word, 1 << 8, &mut ctx); // ENABLE1_W1TS
        gpio.write(0x14, AccessWidth::Word, 1 << 8, &mut ctx); // OUT1_W1TS
        assert_ne!(gpio.read(0x10, AccessWidth::Word, &mut ctx) & (1 << 8), 0);

        // Configure PIN54 rising edge (INT_TYPE=1 bits 9:7, INT_ENA=1 bits 17:13).
        gpio.write(
            0x74 + 54 * 4,
            AccessWidth::Word,
            (1 << 7) | (1 << 13),
            &mut ctx,
        );
    }
    input.set_pin(54, true);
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
        gpio.poll_external(&mut ctx);
        assert_ne!(
            gpio.read(0x50, AccessWidth::Word, &mut ctx) & (1u32 << (54 - 32)),
            0
        );
    }
    assert_eq!(intc.next_pending().map(|p| p.number), Some(3));
}

#[test]
fn esp32_uart_poll_external_rx_irq() {
    let tx = Arc::new(Mutex::new(Vec::new()));
    let rx = Arc::new(Mutex::new(VecDeque::new()));
    let mut uart = Esp32C3Uart::new(
        "UART0",
        "apb",
        Some(21),
        Some(Box::new(BufUart { tx, rx: rx.clone() })),
    );
    let state = Esp32C3IntMatrixState::shared();
    let mut intc = Esp32C3IntController::new(state.clone());
    let mut mmio = Esp32C3IntMatrixMmio::new("INT_MATRIX", state);
    let mut clocks = ClockTree::new();
    clocks.set_hz("apb", 80_000_000);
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
        mmio.write(21 * 4, AccessWidth::Word, 4, &mut ctx);
        mmio.write(0x104, AccessWidth::Word, 1 << 4, &mut ctx);
        mmio.write(0x118 + 3 * 4, AccessWidth::Word, 2, &mut ctx);
        uart.write(0x0C, AccessWidth::Word, 1 << 0, &mut ctx); // INT_ENA RXFIFO_FULL
    }
    assert!(intc.next_pending().is_none());
    rx.lock().unwrap().push_back(0x00);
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
        uart.poll_external(&mut ctx);
    }
    assert_eq!(intc.next_pending().map(|p| p.number), Some(4));
}

#[test]
fn wifi_mac_wdev_sys_time_and_compat_aliases() {
    use rsemu_ip_esp32::wifi_mac::{
        Esp32WifiMac, INT_TX_COMPLETE, REG_INT_CLR, REG_INT_ENA, REG_INT_STATUS, REG_RX_BASE,
        REG_RX_LAST, REG_RX_NEXT, REG_TX_SLOT0_PLCP0, REG_TX_SLOT0_START, REG_WDEV_SYS_TIME,
        TX_START_TRIGGER, WDEV_INT_CLR_ALIAS, WDEV_INT_ENA_ALIAS, WDEV_INT_STATUS_ALIAS,
        WDEV_RXBASE_ALIAS, WDEV_RXLAST_ALIAS, WDEV_RXNEXT_ALIAS,
    };

    struct SimpleDma {
        base: u64,
        bytes: Vec<u8>,
    }
    impl rsemu_core::DmaMemory for SimpleDma {
        fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
            let off = addr
                .checked_sub(self.base)
                .ok_or_else(|| format!("unmapped {addr:#x}"))? as usize;
            let end = off
                .checked_add(buf.len())
                .ok_or_else(|| format!("overflow {addr:#x}"))?;
            if end > self.bytes.len() {
                return Err(format!("oob {addr:#x}"));
            }
            buf.copy_from_slice(&self.bytes[off..end]);
            Ok(())
        }
        fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
            let off = addr
                .checked_sub(self.base)
                .ok_or_else(|| format!("unmapped {addr:#x}"))? as usize;
            let end = off
                .checked_add(data.len())
                .ok_or_else(|| format!("overflow {addr:#x}"))?;
            if end > self.bytes.len() {
                return Err(format!("oob {addr:#x}"));
            }
            self.bytes[off..end].copy_from_slice(data);
            Ok(())
        }
    }

    let mut mac = Esp32WifiMac::new("WIFI_MAC", Some(0), None);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut intc = NullInterruptController;
    let mut stop = false;
    let mut dma = SimpleDma {
        base: 0x3FC8_0000,
        bytes: vec![0u8; 64],
    };

    // Prepare a single TX descriptor with OWNER=1, EOF=1, len=0 to raise INT_TX_COMPLETE.
    let desc_word0 = (1u32 << 31) | (1u32 << 30);
    dma.bytes[0..4].copy_from_slice(&desc_word0.to_le_bytes());

    {
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            Some(&mut dma),
        );
        assert_eq!(mac.read(REG_WDEV_SYS_TIME, AccessWidth::Word, &mut ctx), 0);

        // Writing RX_BASE via alias mirrors canonical REG_RX_BASE and initializes RX_NEXT.
        mac.write(WDEV_RXBASE_ALIAS, AccessWidth::Word, 0x3FC8_1000, &mut ctx);
        assert_eq!(
            mac.read(REG_RX_BASE, AccessWidth::Word, &mut ctx),
            0x3FC8_1000
        );
        assert_eq!(
            mac.read(WDEV_RXBASE_ALIAS, AccessWidth::Word, &mut ctx),
            0x3FC8_1000
        );
        assert_eq!(
            mac.read(REG_RX_NEXT, AccessWidth::Word, &mut ctx),
            0x3FC8_1000
        );
        assert_eq!(
            mac.read(WDEV_RXNEXT_ALIAS, AccessWidth::Word, &mut ctx),
            0x3FC8_1000
        );

        // Canonical write reflected on alias for RX_NEXT and RX_LAST, and vice versa.
        mac.write(REG_RX_NEXT, AccessWidth::Word, 0x3FC8_100C, &mut ctx);
        assert_eq!(
            mac.read(WDEV_RXNEXT_ALIAS, AccessWidth::Word, &mut ctx),
            0x3FC8_100C
        );
        mac.write(WDEV_RXLAST_ALIAS, AccessWidth::Word, 0x3FC8_1018, &mut ctx);
        assert_eq!(
            mac.read(REG_RX_LAST, AccessWidth::Word, &mut ctx),
            0x3FC8_1018
        );

        // INT_ENA mirrors cleanly between canonical and alias offsets.
        mac.write(WDEV_INT_ENA_ALIAS, AccessWidth::Word, 0x03, &mut ctx);
        assert_eq!(mac.read(REG_INT_ENA, AccessWidth::Word, &mut ctx), 0x03);
        mac.write(REG_INT_ENA, AccessWidth::Word, 0x01, &mut ctx);
        assert_eq!(
            mac.read(WDEV_INT_ENA_ALIAS, AccessWidth::Word, &mut ctx),
            0x01
        );

        // Trigger TX completion and verify INT_STATUS / WDEV_INT_STATUS_ALIAS & W1C clear.
        mac.write(REG_TX_SLOT0_PLCP0, AccessWidth::Word, 0x3FC8_0000, &mut ctx);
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
            mac.read(WDEV_INT_STATUS_ALIAS, AccessWidth::Word, &mut ctx),
            INT_TX_COMPLETE
        );
        // WDEV_INT_STATUS_ALIAS is RO.
        mac.write(WDEV_INT_STATUS_ALIAS, AccessWidth::Word, 0, &mut ctx);
        assert_eq!(
            mac.read(REG_INT_STATUS, AccessWidth::Word, &mut ctx),
            INT_TX_COMPLETE
        );
        // Clear via WDEV_INT_CLR_ALIAS.
        mac.write(
            WDEV_INT_CLR_ALIAS,
            AccessWidth::Word,
            INT_TX_COMPLETE,
            &mut ctx,
        );
        assert_eq!(mac.read(REG_INT_STATUS, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(mac.read(WDEV_INT_CLR_ALIAS, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(mac.read(REG_INT_CLR, AccessWidth::Word, &mut ctx), 0);
    }

    // Verify REG_WDEV_SYS_TIME advances with virtual time (in microseconds) and is RO.
    let mut ctx_later = SimContext::new(
        ms_to_ps(25) + 432_000_000,
        &mut clocks,
        &mut sched,
        &mut intc,
        PeriphId(0),
        &mut stop,
        None,
    );
    assert_eq!(
        mac.read(REG_WDEV_SYS_TIME, AccessWidth::Word, &mut ctx_later),
        25_432
    );
    mac.write(
        REG_WDEV_SYS_TIME,
        AccessWidth::Word,
        0xDEAD_BEEF,
        &mut ctx_later,
    );
    assert_eq!(
        mac.read(REG_WDEV_SYS_TIME, AccessWidth::Word, &mut ctx_later),
        25_432
    );
}

#[test]
fn esp32_rom_wifi_and_c_helper_stubs() {
    let ets = rsemu_ip_esp32::encode_rom_stub("ets_printf").unwrap();
    assert_eq!(ets, vec![0x01, 0x45, 0x82, 0x80]);

    let expected = [
        ("strcpy", 28usize),
        ("strncpy", 56usize),
        ("strncmp", 52usize),
        ("bswapsi2", 48usize),
        ("ctzsi2", 44usize),
        ("ffssi2", 44usize),
    ];
    for (name, len) in expected {
        let code = rsemu_ip_esp32::encode_rom_stub(name).unwrap();
        assert_eq!(code.len(), len, "unexpected size for ROM stub '{name}'");
        assert_eq!(code.len() % 4, 0);
        let last = u32::from_le_bytes(code[code.len() - 4..].try_into().unwrap());
        assert_eq!(last, 0x0000_8067, "stub '{name}' should end with ret");
    }
}

#[test]
fn gpio_v2_offsets_and_pcpu_int_status() {
    use rsemu_ip_esp32::{
        Esp32C3Gpio, Esp32ClicController, Esp32ClicIntMtxMmio, Esp32ClicState, Esp32GpioLayout,
    };

    let mut gpio =
        Esp32C3Gpio::with_num_pins("GPIO", Some(31), 29).with_layout(Esp32GpioLayout::V2);
    let h = gpio.input_handle();
    let state = Esp32ClicState::shared();
    let mut intc = Esp32ClicController::new(state.clone());
    let mut mtx = Esp32ClicIntMtxMmio::new("INT_MATRIX", state).with_status_base(0x150);
    let mut clocks = ClockTree::new();
    let mut sched = EventScheduler::new();
    let mut stop = false;

    h.set_pin(3, true);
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
        // V2 IN0 is at 0x64 (not 0x3C), ENABLE is at 0x34/0x38/0x3C.
        assert_eq!(
            gpio.read(0x64, AccessWidth::Word, &mut ctx) & (1 << 3),
            1 << 3
        );
        assert_eq!(gpio.read(0x3C, AccessWidth::Word, &mut ctx), 0);
        // Configure GPIO3 rising-edge IRQ at V2 PIN3 offset 0xD4 + 3*4 = 0xE0.
        gpio.write(
            0xD4 + 3 * 4,
            AccessWidth::Word,
            (1 << 13) | (1 << 7),
            &mut ctx,
        );
    }
    h.set_pin(3, false);
    {
        let mut ctx = SimContext::new(
            10,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        gpio.poll_external(&mut ctx);
    }
    h.set_pin(3, true);
    {
        let mut ctx = SimContext::new(
            20,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        gpio.poll_external(&mut ctx);
        assert_eq!(
            gpio.read(0x74, AccessWidth::Word, &mut ctx) & (1 << 3),
            1 << 3
        ); // STATUS
        assert_eq!(
            gpio.read(0xA4, AccessWidth::Word, &mut ctx) & (1 << 3),
            1 << 3
        ); // PCPU_INT
        // CLIC INT_MTX CORE_0_INTR_STATUS[0] at 0x150 mirrors source 31.
        assert_eq!(
            mtx.read(0x150, AccessWidth::Word, &mut ctx) & (1 << 31),
            1 << 31
        );
        gpio.write(0x7C, AccessWidth::Word, 1 << 3, &mut ctx); // STATUS_W1TC
        assert_eq!(gpio.read(0x74, AccessWidth::Word, &mut ctx), 0);
        assert_eq!(gpio.read(0xA4, AccessWidth::Word, &mut ctx), 0);
    }
}

#[test]
fn c2_int_matrix_offsets_and_clic_status_base() {
    use rsemu_ip_esp32::{
        Esp32C3IntMatrixLayout, Esp32ClicController, Esp32ClicIntMtxMmio, Esp32ClicState,
    };

    let state = Esp32C3IntMatrixState::shared();
    let mut intc = Esp32C3IntController::new(state.clone());
    let mut mmio =
        Esp32C3IntMatrixMmio::new("INT_MATRIX", state).with_layout(Esp32C3IntMatrixLayout::C2);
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
        // ESP32-C2 maps source 23 (TG0_T0_LEVEL) -> line 17, enable @ 0x0B8, pri(17) @ 0x0C8+17*4, thresh @ 0x148.
        mmio.write(23 * 4, AccessWidth::Word, 17, &mut ctx);
        mmio.write(0x0B8, AccessWidth::Word, 1 << 17, &mut ctx);
        mmio.write(0x0C8 + 17 * 4, AccessWidth::Word, 3, &mut ctx);
        mmio.write(0x148, AccessWidth::Word, 1, &mut ctx);
        assert_eq!(mmio.read(0x0B8, AccessWidth::Word, &mut ctx), 1 << 17);
        assert_eq!(mmio.read(0x0C8 + 17 * 4, AccessWidth::Word, &mut ctx), 3);
    }
    intc.raise_irq(23);
    assert_eq!(intc.next_pending().map(|p| p.number), Some(17));
    {
        let mut ctx = SimContext::new(
            10,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );
        assert_eq!(mmio.read(0x0AC, AccessWidth::Word, &mut ctx), 1 << 23); // INTR_STATUS_0
        assert_eq!(mmio.read(0x0C4, AccessWidth::Word, &mut ctx), 1 << 17); // CPU_INT_EIP_STATUS
    }

    // Verify CLIC status_base=0x108 (ESP32-C61) exposes source 46 in word 1.
    let cstate = Esp32ClicState::shared();
    let mut cintc = Esp32ClicController::new(cstate.clone());
    let mut cmtx = Esp32ClicIntMtxMmio::new("INT_MATRIX", cstate).with_status_base(0x108);
    cintc.raise_irq(46);
    let mut ctx = SimContext::new(
        20,
        &mut clocks,
        &mut sched,
        &mut cintc,
        PeriphId(0),
        &mut stop,
        None,
    );
    assert_eq!(
        cmtx.read(0x10C, AccessWidth::Word, &mut ctx),
        1 << (46 - 32)
    );
}

#[test]
fn systimer_comp0_load_arms_at_0x50() {
    use rsemu_ip_esp32::Esp32C3Systimer;

    let mut st = Esp32C3Systimer::new("SYSTIMER", [Some(37), None, None]);
    let mut clocks = ClockTree::new();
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
        st.write(0x34, AccessWidth::Word, (1 << 30) | 16_000, &mut ctx); // TARGET0_CONF: 1ms periodic
        st.write(0x50, AccessWidth::Word, 1, &mut ctx); // COMP0_LOAD @ 0x50
        st.write(0x00, AccessWidth::Word, (1 << 31) | (1 << 24), &mut ctx); // TARGET0_WORK_EN
    }
    assert_eq!(sched.next_fire_time(), Some(1_000_000_000));
}

#[test]
fn esp32_extmem_c3_s3_and_l1cache_semantics() {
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

    // Variant parsing
    assert_eq!(ExtmemVariant::from_param("c3").unwrap(), ExtmemVariant::C3);
    assert_eq!(ExtmemVariant::from_param("s3").unwrap(), ExtmemVariant::S3);
    assert_eq!(
        ExtmemVariant::from_param("l1cache").unwrap(),
        ExtmemVariant::L1Cache
    );
    assert_eq!(
        ExtmemVariant::from_param("esp32h2").unwrap(),
        ExtmemVariant::L1Cache
    );
    assert!(ExtmemVariant::from_param("unknown").is_err());

    // ESP32-C3: CACHE_STATE idle, ICACHE_CTRL RW, SYNC/LOCK auto-complete, REG_DATE RO
    let mut c3 = Esp32Extmem::new("EXTMEM", ExtmemVariant::C3);
    assert_eq!(c3.variant(), ExtmemVariant::C3);
    assert_eq!(c3.read(0x000, AccessWidth::Word, &mut ctx), 0);
    assert_eq!(c3.read(0x004, AccessWidth::Word, &mut ctx), 3);
    assert_eq!(c3.read(0x0B0, AccessWidth::Word, &mut ctx), 1);
    assert_eq!(c3.read(0x3FC, AccessWidth::Word, &mut ctx), 0x0200_7160);
    // RO CACHE_STATE ignores writes
    c3.write(0x0B0, AccessWidth::Word, 0, &mut ctx);
    assert_eq!(c3.read(0x0B0, AccessWidth::Word, &mut ctx), 1);
    // Sub-word access on ICACHE_CTRL & VADDR
    c3.write(0x000, AccessWidth::Byte, 1, &mut ctx);
    assert_eq!(c3.read(0x000, AccessWidth::Word, &mut ctx), 1);
    assert_eq!(c3.read(0x000, AccessWidth::Byte, &mut ctx), 1);
    c3.write(0x054, AccessWidth::Word, 0x4200_1000, &mut ctx);
    assert_eq!(c3.read(0x054, AccessWidth::Word, &mut ctx), 0x4200_1000);
    // Trigger SYNC/LOCK/PRELOAD -> trigger bits clear, DONE bit stays 1
    c3.write(0x028, AccessWidth::Word, 1, &mut ctx);
    assert_eq!(c3.read(0x028, AccessWidth::Word, &mut ctx), 1 << 1);
    c3.write(0x01C, AccessWidth::Word, 0x3, &mut ctx);
    assert_eq!(c3.read(0x01C, AccessWidth::Word, &mut ctx), 1 << 2);
    c3.write(0x034, AccessWidth::Word, 0x1, &mut ctx);
    assert_eq!(c3.read(0x034, AccessWidth::Word, &mut ctx), 1 << 1);
    // Reset restores defaults
    c3.reset();
    assert_eq!(c3.read(0x000, AccessWidth::Word, &mut ctx), 0);
    assert_eq!(c3.read(0x054, AccessWidth::Word, &mut ctx), 0x4200_0000);

    // ESP32-S3: CACHE_STATE @ 0x130 reports ICACHE_STATE[11:0]=1 & DCACHE_STATE[23:12]=1
    let mut s3 = Esp32Extmem::new("EXTMEM", ExtmemVariant::S3);
    assert_eq!(s3.read(0x130, AccessWidth::Word, &mut ctx), 0x0000_1001);
    s3.write(0x130, AccessWidth::Word, 0, &mut ctx);
    assert_eq!(s3.read(0x130, AccessWidth::Word, &mut ctx), 0x0000_1001);
    // DCACHE_SYNC_CTRL (0x044) & ICACHE_SYNC_CTRL (0x0DC)
    s3.write(0x044, AccessWidth::Word, 0x7, &mut ctx);
    assert_eq!(s3.read(0x044, AccessWidth::Word, &mut ctx), 1 << 3);
    s3.write(0x0DC, AccessWidth::Word, 0x1, &mut ctx);
    assert_eq!(s3.read(0x0DC, AccessWidth::Word, &mut ctx), 1 << 1);
    assert_eq!(s3.read(0x3FC, AccessWidth::Word, &mut ctx), 0x0210_1040);

    // ESP32-C6 / H2: L1Cache reset defaults & SYNC/LOCK/PRELOAD auto-completion
    let mut l1 = Esp32Extmem::new("EXTMEM", ExtmemVariant::L1Cache);
    assert_eq!(l1.read(0x018, AccessWidth::Word, &mut ctx), 0x20);
    assert_eq!(l1.read(0x01C, AccessWidth::Word, &mut ctx), 0x4);
    assert_eq!(l1.read(0x09C, AccessWidth::Word, &mut ctx), 0x3F);
    l1.write(0x088, AccessWidth::Word, 0x3, &mut ctx);
    assert_eq!(l1.read(0x088, AccessWidth::Word, &mut ctx), 1 << 2);
    l1.write(0x098, AccessWidth::Word, 0xF, &mut ctx);
    assert_eq!(l1.read(0x098, AccessWidth::Word, &mut ctx), 1 << 4);
    l1.write(0x0D8, AccessWidth::Word, 0x1, &mut ctx);
    assert_eq!(l1.read(0x0D8, AccessWidth::Word, &mut ctx), 1 << 1);
    // Write-only INT_CLR reads back 0
    l1.write(0x228, AccessWidth::Word, 0xFF, &mut ctx);
    assert_eq!(l1.read(0x228, AccessWidth::Word, &mut ctx), 0);
}

#[test]
fn esp32_rom_cache_stubs() {
    for (name, len) in [
        ("ret_32", 8usize),
        ("cache_enable_icache_c3", 28usize),
        ("cache_disable_icache_c3", 24usize),
    ] {
        let code = rsemu_ip_esp32::encode_rom_stub(name).unwrap();
        assert_eq!(code.len(), len, "unexpected size for ROM stub '{name}'");
        assert_eq!(code.len() % 4, 0);
        let last = u32::from_le_bytes(code[code.len() - 4..].try_into().unwrap());
        assert_eq!(last, 0x0000_8067, "stub '{name}' should end with ret");
    }
}
