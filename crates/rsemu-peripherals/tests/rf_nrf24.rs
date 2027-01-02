//! Integration tests for generic `RfMedium` and `Nrf24l01` SPI transceiver.

use std::sync::{Arc, Mutex};

use rsemu_core::{LinkMedium, SpiSlave};
use rsemu_peripherals::{Nrf24Config, Nrf24l01, RfMedium, RfMediumConfig};

fn spi_cmd(dev: &mut Nrf24l01, tx: &[u8]) -> Vec<u8> {
    dev.chip_select(true);
    let rx: Vec<u8> = tx.iter().map(|&b| dev.transfer(b)).collect();
    dev.chip_select(false);
    rx
}

#[test]
fn nrf24l01_pair_exchanges_payload_over_shared_rf_medium_with_irq() {
    let mut medium = RfMedium::new(RfMediumConfig::default());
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

    // Power up: TX = PTX (0x0A), RX = PRX (0x0B)
    spi_cmd(&mut tx_radio, &[0x20, 0x0A]);
    spi_cmd(&mut rx_radio, &[0x20, 0x0B]);
    rx_handle.set_ce(true);

    // Load 9-byte payload into TX FIFO and pulse CE to transmit.
    let mut w_payload = vec![0xA0]; // W_TX_PAYLOAD
    w_payload.extend_from_slice(b"HELLO_RF!");
    spi_cmd(&mut tx_radio, &w_payload);
    tx_handle.set_ce(true);

    // TX_DS should be set immediately; RX should not receive until airtime elapses.
    assert_ne!(tx_handle.status() & (1 << 5), 0);
    assert_eq!(rx_handle.rx_fifo_len(), 0);
    let deliver_at = medium.next_delivery_ps().expect("in-flight RF packet");
    assert!(deliver_at > 0);

    // Advance virtual time to delivery timestamp.
    medium.sync_time(deliver_at);
    assert_eq!(rx_handle.rx_fifo_len(), 1);
    assert_ne!(rx_handle.status() & (1 << 6), 0, "RX_DR must be set");

    // IRQ should have transitioned LOW (active-low).
    let irqs = rx_irq_levels.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs.last().copied(), Some(false));

    // Read RX payload over SPI.
    let mut r_cmd = vec![0x61]; // R_RX_PAYLOAD
    r_cmd.extend_from_slice(&[0xFF; 9]);
    let resp = spi_cmd(&mut rx_radio, &r_cmd);
    assert_eq!(&resp[1..], b"HELLO_RF!");

    // Clear RX_DR (W1C) -> IRQ de-asserts back HIGH.
    spi_cmd(&mut rx_radio, &[0x27, 1 << 6]);
    assert_eq!(rx_handle.status() & (1 << 6), 0);
    let irqs_after = rx_irq_levels.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(irqs_after.last().copied(), Some(true));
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

    spi_cmd(&mut tx_radio, &[0xA0, 1, 2, 3, 4]);
    tx_radio.handle().set_ce(true);

    let deliver_at = medium.next_delivery_ps().expect("in-flight");
    medium.sync_time(deliver_at);
    assert_eq!(rx_radio.handle().rx_fifo_len(), 0);
}
