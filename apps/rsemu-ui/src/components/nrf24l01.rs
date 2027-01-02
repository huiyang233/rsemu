//! Nordic nRF24L01+ 2.4 GHz GFSK SPI transceiver component card & property editor.

use std::collections::HashMap;

use rune::{El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{
    bus_dropdown, component_frame, pin_dropdown, pin_pill, tertiary_pin_dropdown,
};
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
    let bus = b.bus.as_deref().unwrap_or("SPI1");
    let csn = b.pin.as_deref().unwrap_or("-");
    let ce = b.secondary_pin.as_deref().unwrap_or("-");
    let irq = b.tertiary_pin.as_deref().unwrap_or("-");
    let freq = if b.freq_mhz == 0 { 2402 } else { b.freq_mhz };
    let ch = freq.saturating_sub(2400);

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
                .child(badge("2.4G GFSK", p.purple, p.purple.alpha(0.16)))
                .child(
                    text(format!("CH{ch} · {freq} MHz"))
                        .font(mono(9.5, 600.0))
                        .color(p.text_dim),
                ),
        )
        .child(
            text(format!("CSN {csn} · CE {ce} · IRQ {irq}"))
                .font(mono(9.5, 500.0))
                .color(p.text_muted)
                .single_line(),
        );

    if let Some(st) = rf_stats {
        inner = inner.child(
            text(format!(
                "TX {} · RX {} · COL {}",
                st.packets_sent, st.packets_delivered, st.packets_collided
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
    conflicts: &HashMap<String, Vec<String>>,
) -> El {
    let id = b.id;
    let csn = b.pin.as_deref().unwrap_or("PA4");
    let ce = b.secondary_pin.as_deref().unwrap_or("PB0");
    let irq = b.tertiary_pin.as_deref().unwrap_or("PB1");
    let freq = if b.freq_mhz == 0 { 2402 } else { b.freq_mhz };
    let dd_key = format!("nrf24-freq-{id}");
    let cur = format!("{freq} MHz");
    let opts = vec![
        ("2402 MHz".to_string(), None),
        ("2420 MHz".to_string(), None),
        ("2440 MHz".to_string(), None),
        ("2476 MHz".to_string(), None),
    ];

    col()
        .w_full()
        .gap(8.0)
        .child(bus_dropdown(
            b,
            ctx.t("SPI 总线", "SPI Bus"),
            is_riscv,
            s,
            ctx,
        ))
        .child(pin_dropdown(
            "nrf24-csn",
            ctx.t("片选引脚 (CSN)", "Chip Select (CSN)"),
            b,
            csn,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(pin_dropdown(
            "nrf24-ce",
            ctx.t("使能引脚 (CE)", "Chip Enable (CE)"),
            b,
            ce,
            true,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(tertiary_pin_dropdown(
            "nrf24-irq",
            ctx.t("中断引脚 (IRQ)", "Interrupt (IRQ)"),
            b,
            irq,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(dropdown_select(
            &dd_key,
            ctx.t("默认频点", "Default Frequency"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(dd_key.as_str()),
            ctx.p,
            move |s, val| {
                let mhz = val
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<u32>().ok())
                    .unwrap_or(2402);
                s.set_editor_freq_mhz(id, mhz);
            },
        ))
}
