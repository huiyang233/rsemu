use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, ClockTree, EventScheduler, I2cSlave, InterruptController, MmioPeripheral,
    NullInterruptController, PeriphId, SimContext, SpiSlave, UartDevice, ms_to_ps,
};

use crate::{
    Esp32C3Gpio, Esp32C3I2c, Esp32C3IntController, Esp32C3IntMatrixMmio, Esp32C3IntMatrixState,
    Esp32C3Spi, Esp32C3Systimer, Esp32C3Timg, Esp32C3Uart,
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
        st.write(0x58, AccessWidth::Word, 1, &mut ctx); // COMP0_LOAD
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
