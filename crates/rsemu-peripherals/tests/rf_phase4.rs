//! Integration tests for Phase 4 flight-controller wireless & bus peripherals:
//! - Semtech `Sx1262` (Sub-GHz LoRa)
//! - Semtech `Sx1280` (2.4 GHz ELRS FLRC/LoRa)
//! - `TransparentRadio` (SiK / EBYTE UART-to-RF)
//! - `VirtualCanBus` (DroneCAN / UAVCAN multi-node broadcast)

use std::sync::{Arc, Mutex};

use rsemu_core::{CanFrame, CanNode, LinkMedium, SpiSlave, UartDevice};
use rsemu_peripherals::{
    CanBusConfig, RfMedium, RfMediumConfig, Sx1262, Sx1262Config, Sx1280, Sx1280Config,
    TransparentRadio, TransparentRadioConfig, VirtualCanBus,
};

fn spi_xfer<T: SpiSlave>(dev: &mut T, tx: &[u8]) -> Vec<u8> {
    dev.chip_select(true);
    let rx: Vec<u8> = tx.iter().map(|&b| dev.transfer(b)).collect();
    dev.chip_select(false);
    rx
}

#[test]
fn sx1262_lora_tx_rx_over_shared_rf_medium_with_dio1() {
    let mut medium = RfMedium::new(RfMediumConfig::default());
    let mut tx = Sx1262::new(medium.clone(), Sx1262Config::default());
    let mut rx = Sx1262::new(medium.clone(), Sx1262Config::default());

    let dio1_events = Arc::new(Mutex::new(Vec::<bool>::new()));
    let dio1_log = dio1_events.clone();
    rx.handle().set_dio1_sink(move |high| {
        if let Ok(mut v) = dio1_log.lock() {
            v.push(high);
        }
    });

    // Configure 915 MHz: rf_freq = (915_000_000 << 25) / 32_000_000
    let rf_freq = (((915_000_000u64) << 25) / 32_000_000) as u32;
    let freq_cmd = [
        0x86,
        (rf_freq >> 24) as u8,
        (rf_freq >> 16) as u8,
        (rf_freq >> 8) as u8,
        rf_freq as u8,
    ];
    spi_xfer(&mut tx, &[0x8A, 0x01]); // SetPacketType(LoRa)
    spi_xfer(&mut rx, &[0x8A, 0x01]);
    spi_xfer(&mut tx, &freq_cmd);
    spi_xfer(&mut rx, &freq_cmd);
    assert!(tx.handle().freq_hz().abs_diff(915_000_000) < 100);

    // Buffer base & payload len = 10
    spi_xfer(&mut tx, &[0x8F, 0x00, 0x80]);
    spi_xfer(&mut rx, &[0x8F, 0x00, 0x80]);
    spi_xfer(&mut tx, &[0x8C, 0x00, 0x08, 0x00, 10, 0x01, 0x00]); // SetPacketParams(len=10)

    // Write payload and enter RX on peer
    let mut wbuf = vec![0x0E, 0x00];
    wbuf.extend_from_slice(b"MAVLINK_OK");
    spi_xfer(&mut tx, &wbuf);
    spi_xfer(&mut rx, &[0x82, 0x00, 0x00, 0x00]); // SetRx
    spi_xfer(&mut tx, &[0x83, 0x00, 0x00, 0x00]); // SetTx

    assert_eq!(
        tx.handle().irq_status() & 0x0001,
        0,
        "TxDone waits for airtime"
    );
    let deliver_at = medium.next_delivery_ps().expect("in-flight LoRa packet");
    medium.sync_time(deliver_at);
    assert_ne!(
        tx.handle().irq_status() & 0x0001,
        0,
        "TxDone set after airtime"
    );

    // Peer received packet -> DIO1 HIGH, RxDone set, GetRxBufferStatus = (10, 0x80).
    assert_ne!(rx.handle().irq_status() & 0x0002, 0, "RxDone set");
    let irqs = dio1_events.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs.last().copied(), Some(true));

    let buf_status = spi_xfer(&mut rx, &[0x13, 0x00, 0x00, 0x00]);
    assert_eq!(buf_status[2], 10);
    assert_eq!(buf_status[3], 0x80);

    let mut rbuf = vec![0x1E, 0x80, 0x00];
    rbuf.extend_from_slice(&[0x00; 10]);
    let resp = spi_xfer(&mut rx, &rbuf);
    assert_eq!(&resp[3..], b"MAVLINK_OK");

    // Clear IRQ -> DIO1 returns LOW.
    spi_xfer(&mut rx, &[0x02, 0x00, 0x02]);
    let irqs_after = dio1_events.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs_after.last().copied(), Some(false));
}

#[test]
fn sx1280_flrc_24ghz_elrs_exchange() {
    let mut medium = RfMedium::new(RfMediumConfig::default());
    let mut tx = Sx1280::new(medium.clone(), Sx1280Config::default());
    let mut rx = Sx1280::new(medium.clone(), Sx1280Config::default());

    // Configure 2.42 GHz FLRC (ELRS 2.4GHz style): rfFreq = (freq_hz << 18) / 52_000_000
    let rf_freq = (((2_420_000_000u64) << 18) / 52_000_000) as u32;
    let freq_cmd = [
        0x86,
        ((rf_freq >> 16) & 0xFF) as u8,
        ((rf_freq >> 8) & 0xFF) as u8,
        (rf_freq & 0xFF) as u8,
    ];
    spi_xfer(&mut tx, &[0x8A, 0x03]); // SetPacketType(FLRC)
    spi_xfer(&mut rx, &[0x8A, 0x03]);
    spi_xfer(&mut tx, &freq_cmd);
    spi_xfer(&mut rx, &freq_cmd);
    assert!(tx.handle().freq_hz().abs_diff(2_420_000_000) < 500);

    // Custom 4-byte FLRC SyncWord 1 at 0x09CE
    spi_xfer(&mut tx, &[0x18, 0x09, 0xCE, 0xDE, 0xAD, 0xBE, 0xEF]);
    spi_xfer(&mut rx, &[0x18, 0x09, 0xCE, 0xDE, 0xAD, 0xBE, 0xEF]);

    // FLRC PacketParams (payload_len = 8 at index 5)
    spi_xfer(&mut tx, &[0x8C, 0, 0, 0, 0, 8, 0, 0]);
    let mut wbuf = vec![0x1A, 0x00];
    wbuf.extend_from_slice(b"ELRS_24G");
    spi_xfer(&mut tx, &wbuf);

    spi_xfer(&mut rx, &[0x82, 0x00, 0x00, 0x00]); // SetRx
    spi_xfer(&mut tx, &[0x83, 0x00, 0x00, 0x00]); // SetTx

    let deliver_at = medium.next_delivery_ps().expect("in-flight FLRC packet");
    medium.sync_time(deliver_at);

    let mut rbuf = vec![0x1B, 0x00, 0x00];
    rbuf.extend_from_slice(&[0x00; 8]);
    let resp = spi_xfer(&mut rx, &rbuf);
    assert_eq!(&resp[3..], b"ELRS_24G");
}

#[test]
fn transparent_radio_filters_by_freq_and_net_id() {
    let mut medium = RfMedium::new(RfMediumConfig::default());
    let mut fc = TransparentRadio::new(medium.clone(), TransparentRadioConfig::default());
    let mut gcs = TransparentRadio::new(medium.clone(), TransparentRadioConfig::default());
    let mut other = TransparentRadio::new(
        medium.clone(),
        TransparentRadioConfig {
            net_id: vec![0x99], // different NetID
            ..TransparentRadioConfig::default()
        },
    );

    for &b in b"$MAV" {
        fc.on_tx(b);
    }
    let deliver_at = medium.next_delivery_ps().expect("in-flight bytes");
    medium.sync_time(deliver_at);

    let mut got = Vec::new();
    while let Some(b) = gcs.poll_rx() {
        got.push(b);
    }
    assert_eq!(got, b"$MAV");
    assert_eq!(other.poll_rx(), None);
}

#[test]
fn virtual_can_bus_broadcasts_dronecan_frames() {
    let mut bus = VirtualCanBus::new(CanBusConfig {
        bitrate_bps: 1_000_000,
    });
    let mut fc = bus.add_node();
    let mut esc = bus.add_node();
    let mut gps = bus.add_node();

    let frame = CanFrame {
        id: 0x1003_E801, // 29-bit DroneCAN extended ID
        ide: true,
        rtr: false,
        data: vec![0x11, 0x22, 0x33, 0x44],
    };
    fc.receive_frame(&frame);

    // Not yet delivered before bitrate propagation time elapses.
    assert!(esc.poll_tx().is_none());
    let deliver_at = bus.next_delivery_ps().expect("in-flight CAN frame");
    assert!(deliver_at > 0);

    bus.sync_time(deliver_at);
    let rx_esc = esc.poll_tx().expect("ESC receives broadcast");
    let rx_gps = gps.poll_tx().expect("GPS receives broadcast");
    assert!(fc.poll_tx().is_none(), "sender does not receive own echo");
    assert_eq!(rx_esc.id, frame.id);
    assert_eq!(rx_esc.data, frame.data);
    assert_eq!(rx_gps.data, frame.data);
    assert_eq!(bus.stats().frames_sent, 1);
    assert_eq!(bus.stats().frames_delivered, 2);
}
