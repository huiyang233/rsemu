//! Integration tests for generic `RfMedium` (collision, FSPL RSSI, capture export)
//! and `Nrf24l01` SPI transceiver (Enhanced ShockBurst Auto-ACK, retries, MAX_RT).

use std::sync::{Arc, Mutex};

use rsemu_core::{LinkMedium, SpiSlave, us_to_ps};
use rsemu_peripherals::{
    Nrf24Config, Nrf24l01, RfCaptureOutcome, RfMedium, RfMediumConfig, RfModulation, RfPacket,
    RfPosition,
};

fn spi_cmd(dev: &mut Nrf24l01, tx: &[u8]) -> Vec<u8> {
    dev.chip_select(true);
    let rx: Vec<u8> = tx.iter().map(|&b| dev.transfer(b)).collect();
    dev.chip_select(false);
    rx
}

#[test]
fn nrf24l01_esb_auto_ack_and_ack_payload_roundtrip() {
    let mut medium = RfMedium::new(RfMediumConfig {
        enable_capture: true,
        ..RfMediumConfig::default()
    });
    let mut tx_radio = Nrf24l01::new(medium.clone(), Nrf24Config::default());
    let mut rx_radio = Nrf24l01::new(medium.clone(), Nrf24Config::default());

    let tx_handle = tx_radio.handle();
    let rx_handle = rx_radio.handle();

    let rx_irq_levels = Arc::new(Mutex::new(Vec::<bool>::new()));
    let irq_log = rx_irq_levels.clone();
    rx_handle.set_irq_sink(move |lvl| {
        if let Ok(mut v) = irq_log.lock() {
            v.push(lvl);
        }
    });

    // Configure both radios on channel 42 (2442 MHz) with matching 5-byte address.
    let addr = [0x11, 0x22, 0x33, 0x44, 0x55];
    spi_cmd(&mut tx_radio, &[0x25, 42]); // W_REGISTER RF_CH = 42
    spi_cmd(&mut rx_radio, &[0x25, 42]);

    let mut w_tx_addr = vec![0x30]; // W_REGISTER TX_ADDR (0x10)
    w_tx_addr.extend_from_slice(&addr);
    spi_cmd(&mut tx_radio, &w_tx_addr);

    let mut w_rx_addr = vec![0x2A]; // W_REGISTER RX_ADDR_P0 (0x0A)
    w_rx_addr.extend_from_slice(&addr);
    spi_cmd(&mut rx_radio, &w_rx_addr);
    spi_cmd(&mut rx_radio, &[0x31, 9]); // RX_PW_P0 = 9 bytes

    // Enable ACK payloads on PRX (FEATURE.EN_ACK_PAY = bit 1) and preload "ACK!" on pipe 0.
    spi_cmd(&mut rx_radio, &[0x3D, 0x06]); // FEATURE = EN_DPL | EN_ACK_PAY
    spi_cmd(&mut rx_radio, &[0xA8, b'A', b'C', b'K', b'!']); // W_ACK_PAYLOAD pipe 0

    // Power up: TX = PTX (0x0A), RX = PRX (0x0B)
    spi_cmd(&mut tx_radio, &[0x20, 0x0A]);
    spi_cmd(&mut rx_radio, &[0x20, 0x0B]);
    rx_handle.set_ce(true);

    // Load 9-byte payload into TX FIFO and pulse CE to transmit (ESB Auto-ACK enabled).
    let mut w_payload = vec![0xA0]; // W_TX_PAYLOAD
    w_payload.extend_from_slice(b"HELLO_RF!");
    spi_cmd(&mut tx_radio, &w_payload);
    tx_handle.set_ce(true);

    // Under ESB, TX_DS is NOT set yet until the hardware ACK arrives!
    assert_eq!(tx_handle.status() & (1 << 5), 0);
    assert_eq!(rx_handle.rx_fifo_len(), 0);

    // Step 1: Data packet reaches PRX -> PRX sets RX_DR, asserts IRQ LOW, and transmits ACK.
    let deliver_at = medium.next_delivery_ps().expect("in-flight data packet");
    medium.sync_time(deliver_at);
    assert_eq!(rx_handle.rx_fifo_len(), 1);
    assert_ne!(rx_handle.status() & (1 << 6), 0, "RX_DR must be set");
    assert_eq!(rx_handle.rpd(), 1, "RPD set for default -55 dBm >= -64 dBm");

    let irqs = rx_irq_levels.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs.last().copied(), Some(false));

    // Step 2: Hardware ACK reaches PTX -> PTX sets TX_DS and receives "ACK!" payload!
    let ack_at = medium.next_delivery_ps().expect("in-flight ESB ACK frame");
    medium.sync_time(ack_at);
    assert_ne!(tx_handle.status() & (1 << 5), 0, "TX_DS must be set on ACK");
    assert_eq!(tx_handle.observe_tx(), 0x00, "0 lost, 0 retries");
    assert_eq!(
        tx_handle.rx_fifo_len(),
        1,
        "ACK payload queued in PTX RX FIFO"
    );

    let ack_resp = spi_cmd(&mut tx_radio, &[0x61, 0xFF, 0xFF, 0xFF, 0xFF]);
    assert_eq!(&ack_resp[1..], b"ACK!");

    // Read PRX payload over SPI and clear RX_DR (W1C) -> IRQ de-asserts back HIGH.
    let mut r_cmd = vec![0x61];
    r_cmd.extend_from_slice(&[0xFF; 9]);
    let resp = spi_cmd(&mut rx_radio, &r_cmd);
    assert_eq!(&resp[1..], b"HELLO_RF!");

    spi_cmd(&mut rx_radio, &[0x27, 1 << 6]);
    assert_eq!(rx_handle.status() & (1 << 6), 0);
    let irqs_after = rx_irq_levels.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs_after.last().copied(), Some(true));

    // Verify RF capture recorded both the data packet and the ACK frame.
    let records = medium.capture_records();
    assert_eq!(records.len(), 2);
    assert!(!records[0].is_ack);
    assert!(records[1].is_ack);
}

#[test]
fn nrf24l01_esb_auto_retransmit_reaches_max_rt_and_updates_observe_tx() {
    let mut medium = RfMedium::new(RfMediumConfig::default());
    let mut tx_radio = Nrf24l01::new(medium.clone(), Nrf24Config::default());
    let tx_handle = tx_radio.handle();

    let tx_irqs = Arc::new(Mutex::new(Vec::<bool>::new()));
    let irq_log = tx_irqs.clone();
    tx_handle.set_irq_sink(move |lvl| {
        if let Ok(mut v) = irq_log.lock() {
            v.push(lvl);
        }
    });

    // SETUP_RETR = 0x03 => ARD = 250 us, ARC = 3 retries (4 total attempts).
    spi_cmd(&mut tx_radio, &[0x24, 0x03]);
    spi_cmd(&mut tx_radio, &[0x20, 0x0A]); // PWR_UP, PTX
    spi_cmd(&mut tx_radio, &[0xA0, 0xDE, 0xAD, 0xBE, 0xEF]);
    tx_handle.set_ce(true);

    // No peer receiver is present -> advance time in 100 us steps up to 5 ms.
    for step in 1..=50u64 {
        medium.sync_time(us_to_ps(step * 100));
    }

    // 1 initial TX + 3 retries = 4 total transmissions, MAX_RT asserted, PLOS_CNT=1, ARC_CNT=3.
    assert_eq!(medium.stats().packets_sent, 4);
    assert_ne!(tx_handle.status() & (1 << 4), 0, "MAX_RT must be set");
    assert_eq!(tx_handle.status() & (1 << 5), 0, "TX_DS must remain 0");
    assert_eq!(tx_handle.observe_tx(), 0x13, "PLOS_CNT=1, ARC_CNT=3");
    let irqs = tx_irqs.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs.last().copied(), Some(false));

    // Writing RF_CH must reset PLOS_CNT per datasheet §9.1.
    spi_cmd(&mut tx_radio, &[0x25, 10]);
    assert_eq!(tx_handle.observe_tx() & 0xF0, 0);
}

#[test]
fn nrf24l01_rejects_mismatched_channel_or_address() {
    let mut medium = RfMedium::new(RfMediumConfig::default());
    let mut tx_radio = Nrf24l01::new(medium.clone(), Nrf24Config::default());
    let mut rx_radio = Nrf24l01::new(medium.clone(), Nrf24Config::default());

    spi_cmd(&mut tx_radio, &[0x25, 10]); // ch 10
    spi_cmd(&mut rx_radio, &[0x25, 11]); // ch 11 (mismatch!)
    spi_cmd(&mut rx_radio, &[0x31, 4]);
    spi_cmd(&mut tx_radio, &[0x20, 0x0A]);
    spi_cmd(&mut rx_radio, &[0x20, 0x0B]);
    rx_radio.handle().set_ce(true);

    spi_cmd(&mut tx_radio, &[0xB0, 1, 2, 3, 4]); // W_TX_PAYLOAD_NOACK
    tx_radio.handle().set_ce(true);

    let deliver_at = medium.next_delivery_ps().expect("in-flight");
    medium.sync_time(deliver_at);
    assert_eq!(rx_radio.handle().rx_fifo_len(), 0);
}

#[test]
fn rf_medium_co_channel_collision_and_adjacent_channel_isolation() {
    let mut medium = RfMedium::new(RfMediumConfig {
        enable_collision: true,
        enable_capture: true,
        ..RfMediumConfig::default()
    });
    let rx_count = Arc::new(Mutex::new(0u32));
    let rx_c = rx_count.clone();
    let tx1 = medium.register_endpoint(|_| {});
    let tx2 = medium.register_endpoint(|_| {});
    let _rx = medium.register_endpoint(move |_| {
        if let Ok(mut n) = rx_c.lock() {
            *n += 1;
        }
    });

    // Overlapping transmissions on the SAME frequency -> both collide and are dropped.
    medium.transmit(RfPacket {
        sender_id: tx1,
        freq_hz: 2_442_000_000,
        modulation: RfModulation::Gfsk,
        sync_word: vec![0xAA],
        payload: vec![1, 2],
        tx_power_dbm: 0,
        sent_at_ps: 0,
        airtime_ps: us_to_ps(200),
        rssi_dbm: 0,
        ack_requested: false,
        is_ack: false,
    });
    medium.transmit(RfPacket {
        sender_id: tx2,
        freq_hz: 2_442_000_000,
        modulation: RfModulation::Gfsk,
        sync_word: vec![0xAA],
        payload: vec![3, 4],
        tx_power_dbm: 0,
        sent_at_ps: us_to_ps(50),
        airtime_ps: us_to_ps(200),
        rssi_dbm: 0,
        ack_requested: false,
        is_ack: false,
    });
    medium.sync_time(us_to_ps(300));

    assert_eq!(*rx_count.lock().unwrap_or_else(|e| e.into_inner()), 0);
    assert_eq!(medium.stats().packets_collided, 2);
    assert_eq!(
        medium.capture_records()[0].outcome,
        RfCaptureOutcome::DroppedCollision
    );

    // Overlapping transmissions on DIFFERENT frequencies (2442 vs 2450 MHz) -> both succeed!
    medium.transmit(RfPacket {
        sender_id: tx1,
        freq_hz: 2_442_000_000,
        modulation: RfModulation::Gfsk,
        sync_word: vec![0xAA],
        payload: vec![5],
        tx_power_dbm: 0,
        sent_at_ps: us_to_ps(300),
        airtime_ps: us_to_ps(100),
        rssi_dbm: 0,
        ack_requested: false,
        is_ack: false,
    });
    medium.transmit(RfPacket {
        sender_id: tx2,
        freq_hz: 2_450_000_000,
        modulation: RfModulation::Gfsk,
        sync_word: vec![0xAA],
        payload: vec![6],
        tx_power_dbm: 0,
        sent_at_ps: us_to_ps(320),
        airtime_ps: us_to_ps(100),
        rssi_dbm: 0,
        ack_requested: false,
        is_ack: false,
    });
    medium.sync_time(us_to_ps(500));

    assert_eq!(*rx_count.lock().unwrap_or_else(|e| e.into_inner()), 2);
    assert_eq!(medium.stats().packets_delivered, 2);
}

#[test]
fn rf_medium_fspl_distance_rssi_out_of_range_and_json_export() {
    let mut medium = RfMedium::new(RfMediumConfig {
        rx_sensitivity_dbm: Some(-85),
        enable_capture: true,
        ..RfMediumConfig::default()
    });
    let observed_rssi = Arc::new(Mutex::new(Vec::<i8>::new()));
    let rssi_log = observed_rssi.clone();

    let tx = medium.register_endpoint(|_| {});
    let rx = medium.register_endpoint(move |pkt| {
        if let Ok(mut v) = rssi_log.lock() {
            v.push(pkt.rssi_dbm);
        }
    });

    medium.set_endpoint_position(tx, RfPosition::new(0.0, 0.0, 0.0));

    // At 10 m @ 2402 MHz, 0 dBm TX -> FSPL ~= 60 dB -> RSSI ~= -60 dBm (in range!).
    medium.set_endpoint_position(rx, RfPosition::new(10.0, 0.0, 0.0));
    medium.transmit(RfPacket {
        sender_id: tx,
        freq_hz: 2_402_000_000,
        modulation: RfModulation::Gfsk,
        sync_word: vec![0xE7],
        payload: vec![0x11],
        tx_power_dbm: 0,
        sent_at_ps: 0,
        airtime_ps: us_to_ps(100),
        rssi_dbm: 0,
        ack_requested: false,
        is_ack: false,
    });
    medium.sync_time(us_to_ps(100));

    let rssis = observed_rssi.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(rssis.len(), 1);
    assert!(
        (-63..=-57).contains(&rssis[0]),
        "expected ~-60 dBm at 10m, got {}",
        rssis[0]
    );

    // Move receiver to 500 m -> FSPL ~= 94 dB -> RSSI ~= -94 dBm < -85 dBm sensitivity -> dropped!
    medium.set_endpoint_position(rx, RfPosition::new(500.0, 0.0, 0.0));
    medium.transmit(RfPacket {
        sender_id: tx,
        freq_hz: 2_402_000_000,
        modulation: RfModulation::Gfsk,
        sync_word: vec![0xE7],
        payload: vec![0x22],
        tx_power_dbm: 0,
        sent_at_ps: us_to_ps(200),
        airtime_ps: us_to_ps(100),
        rssi_dbm: 0,
        ack_requested: false,
        is_ack: false,
    });
    medium.sync_time(us_to_ps(300));

    assert_eq!(medium.stats().packets_out_of_range, 1);
    assert_eq!(
        observed_rssi.lock().map(|v| v.len()).unwrap_or(0),
        1,
        "out-of-range packet must not be delivered"
    );

    // Verify JSON capture export contains both outcomes.
    let json = medium
        .export_capture_json()
        .expect("export RF capture json");
    assert!(json.contains("\"delivered\""));
    assert!(json.contains("\"dropped_out_of_range\""));
}
