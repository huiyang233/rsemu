//! Transparent UART-to-RF telemetry radio (SiK / 3DR / EBYTE / ELRS) component card & property editor.

use std::collections::HashMap;

use rune::{El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_pill};
use crate::view::theme::{UiCtx, badge, dropdown_select, mono};

pub fn render_card(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let bus = b.bus.as_deref().unwrap_or("USART2");
    let tx = b.pin.as_deref().unwrap_or("-");
    let rx = b.secondary_pin.as_deref().unwrap_or("-");
    let freq = if b.freq_mhz == 0 { 915 } else { b.freq_mhz };
    let net_id = if b.net_id == 0 { 25 } else { b.net_id };
    let air_baud = if b.baud == 0 { 64_000 } else { b.baud };

    let rf_stats = if interactive {
        s.host
            .as_ref()
            .and_then(|h| h.rf_medium.as_ref())
            .map(|m| m.stats())
    } else {
        None
    };

    let mut inner = col()
        .w_full()
        .gap(5.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(bus, ctx)),
        )
        .child(
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(badge("UART RF", p.amber, p.amber_bg))
                .child(
                    text(format!("{freq} MHz · Net {net_id}"))
                        .font(mono(9.5, 600.0))
                        .color(p.text_dim),
                ),
        )
        .child(
            text(format!("TX {tx} · RX {rx} · {}k", air_baud / 1000))
                .font(mono(9.5, 500.0))
                .color(p.text_muted)
                .single_line(),
        );

    if let Some(st) = rf_stats {
        inner = inner.child(
            text(format!(
                "TX {} · RX {}",
                st.packets_sent, st.packets_delivered
            ))
            .font(mono(9.0, 500.0))
            .color(p.accent),
        );
    }

    component_frame(
        b.id,
        186.0,
        selected,
        has_conflict,
        !interactive,
        ctx,
        inner,
    )
}

pub fn render_props(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    is_riscv: bool,
    _conflicts: &HashMap<String, Vec<String>>,
) -> El {
    let id = b.id;
    let freq = if b.freq_mhz == 0 { 915 } else { b.freq_mhz };
    let net_id = if b.net_id == 0 { 25 } else { b.net_id };
    let baud = if b.baud == 0 { 64_000 } else { b.baud };

    let freq_key = format!("radio-freq-{id}");
    let freq_cur = format!("{freq} MHz");
    let freq_opts = vec![
        ("433 MHz".to_string(), None),
        ("868 MHz".to_string(), None),
        ("915 MHz".to_string(), None),
    ];

    let net_key = format!("radio-net-{id}");
    let net_cur = format!("NetID {net_id}");
    let net_opts = vec![
        ("NetID 1".to_string(), None),
        ("NetID 25".to_string(), None),
        ("NetID 42".to_string(), None),
        ("NetID 100".to_string(), None),
    ];

    let baud_key = format!("radio-baud-{id}");
    let baud_cur = format!("{baud}");
    let baud_opts = vec![
        ("9600".to_string(), None),
        ("57600".to_string(), None),
        ("64000".to_string(), None),
        ("115200".to_string(), None),
    ];

    col()
        .w_full()
        .gap(8.0)
        .child(bus_dropdown(
            b,
            ctx.t("UART 通道与引脚", "UART Bus & Pins"),
            is_riscv,
            s,
            ctx,
        ))
        .child(dropdown_select(
            &freq_key,
            ctx.t("工作频段", "RF Frequency"),
            &freq_cur,
            &freq_opts,
            s.open_dropdown.as_deref() == Some(freq_key.as_str()),
            ctx.p,
            move |s, val| {
                let mhz = val
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<u32>().ok())
                    .unwrap_or(915);
                s.set_editor_freq_mhz(id, mhz);
            },
        ))
        .child(dropdown_select(
            &net_key,
            ctx.t("网络 ID (NetID)", "Network ID"),
            &net_cur,
            &net_opts,
            s.open_dropdown.as_deref() == Some(net_key.as_str()),
            ctx.p,
            move |s, val| {
                let nid = val
                    .split_whitespace()
                    .last()
                    .and_then(|x| x.parse::<u8>().ok())
                    .unwrap_or(25);
                s.set_editor_net_id(id, nid);
            },
        ))
        .child(dropdown_select(
            &baud_key,
            ctx.t("空中速率 (bps)", "Air Baud Rate"),
            &baud_cur,
            &baud_opts,
            s.open_dropdown.as_deref() == Some(baud_key.as_str()),
            ctx.p,
            move |s, val| {
                if let Ok(b) = val.parse::<u32>() {
                    s.set_editor_baud(id, b);
                }
            },
        ))
}
