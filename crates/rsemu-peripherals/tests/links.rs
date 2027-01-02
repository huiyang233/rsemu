//! Integration tests for inter-board link media (`UartCrossLink`, `GpioWire`).

use std::sync::{Arc, Mutex};

use rsemu_core::{GpioListener, LinkMedium, UartDevice, us_to_ps};
use rsemu_peripherals::{GpioWire, UartCrossLink, UartLinkConfig};

#[test]
fn uart_cross_link_lossless_and_timed_delivery() {
    let mut cfg = UartLinkConfig::from_baud(115_200);
    // 10 bits / 115200 bps ~= 86.8 us.
    assert!(cfg.latency_ps > us_to_ps(80) && cfg.latency_ps < us_to_ps(95));
    cfg.latency_ps = us_to_ps(50);

    let mut link = UartCrossLink::new(cfg);
    let mut ep_a = link.endpoint_a();
    let mut ep_b = link.endpoint_b();

    link.sync_time(0);
    ep_a.on_tx(b'A');
    ep_b.on_tx(b'B');

    // Before latency elapses, neither side receives the byte yet.
    assert_eq!(ep_b.poll_rx(), None);
    assert_eq!(ep_a.poll_rx(), None);
    assert_eq!(link.next_delivery_ps(), Some(us_to_ps(50)));

    // Advance synchronized virtual time to 50 us -> both sides receive.
    link.sync_time(us_to_ps(50));
    assert_eq!(ep_b.poll_rx(), Some(b'A'));
    assert_eq!(ep_a.poll_rx(), Some(b'B'));
    assert_eq!(link.next_delivery_ps(), None);

    let stats = link.stats();
    assert_eq!(stats.a_to_b_sent, 1);
    assert_eq!(stats.a_to_b_delivered, 1);
    assert_eq!(stats.b_to_a_sent, 1);
    assert_eq!(stats.b_to_a_delivered, 1);
}

#[test]
fn uart_cross_link_deterministic_loss_injection() {
    let cfg = UartLinkConfig {
        latency_ps: 0,
        loss_rate: 0.25,
        seed: 0x1234_5678,
    };

    let run = || {
        let mut link = UartCrossLink::new(cfg);
        let mut a = link.endpoint_a();
        let mut b = link.endpoint_b();
        link.sync_time(0);
        for i in 0..100u8 {
            a.on_tx(i);
        }
        let mut received = Vec::new();
        while let Some(byte) = b.poll_rx() {
            received.push(byte);
        }
        (received, link.stats())
    };

    let (rx1, stats1) = run();
    let (rx2, stats2) = run();
    // Deterministic across runs.
    assert_eq!(rx1, rx2);
    assert_eq!(stats1, stats2);
    assert!(stats1.a_to_b_dropped > 5 && stats1.a_to_b_dropped < 50);
    assert_eq!(stats1.a_to_b_delivered + stats1.a_to_b_dropped, 100);
}

#[test]
fn gpio_wire_forwards_and_inverts_levels() {
    let (mut wire, handle) = GpioWire::new(Some('A'), 4, true);
    let captured = Arc::new(Mutex::new(Vec::<bool>::new()));
    let cap_clone = captured.clone();

    // Drive a level before binding the sink; late-bound sink should receive it immediately.
    wire.pin_changed('B', 4, true); // wrong port -> ignored
    wire.pin_changed('A', 5, true); // wrong pin -> ignored
    wire.pin_changed('A', 4, true); // inverted -> false

    handle.set_sink(move |lvl| {
        if let Ok(mut v) = cap_clone.lock() {
            v.push(lvl);
        }
    });
    wire.pin_changed('A', 4, false); // inverted -> true

    let got = captured.lock().map(|v| v.clone()).unwrap_or_default();
    assert_eq!(got, vec![false, true]);
    let stats = handle.stats();
    assert_eq!(stats.transitions, 2);
    assert_eq!(stats.last_level, Some(true));
}
