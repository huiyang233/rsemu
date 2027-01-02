//! Semtech SX1280 2.4 GHz LoRa / FLRC SPI transceiver (ELRS 2.4G) component card & property editor.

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
    let dio1 = b.secondary_pin.as_deref().unwrap_or("-");
    let rst = b.tertiary_pin.as_deref().unwrap_or("-");
    let freq = if b.freq_mhz == 0 { 2440 } else { b.freq_mhz };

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
                .child(badge("2.4G LoRa/FLRC", p.accent, p.accent_bg))
                .child(
                    text(format!("{freq} MHz"))
                        .font(mono(9.5, 600.0))
                        .color(p.text_dim),
                ),
        )
        .child(
            text(format!("CSN {csn} · DIO1 {dio1} · RST {rst}"))
                .font(mono(9.5, 500.0))
                .color(p.text_muted)
                .single_line(),
        );

    if let Some(st) = rf_stats {
        inner = inner.child(
            text(format!(
                "TX {} · RX {} · DROP {}",
                st.packets_sent, st.packets_delivered, st.packets_dropped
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
    let csn = b.pin.as_deref().unwrap_or("PB12");
    let dio1 = b.secondary_pin.as_deref().unwrap_or("PB1");
    let rst = b.tertiary_pin.as_deref().unwrap_or("PB2");
    let freq = if b.freq_mhz == 0 { 2440 } else { b.freq_mhz };
    let dd_key = format!("sx1280-freq-{id}");
    let cur = format!("{freq} MHz");
    let opts = vec![
        ("2400 MHz".to_string(), None),
        ("2420 MHz".to_string(), None),
        ("2440 MHz".to_string(), None),
        ("2480 MHz".to_string(), None),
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
            "sx1280-csn",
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
            "sx1280-dio1",
            ctx.t("中断引脚 (DIO1)", "IRQ Pin (DIO1)"),
            b,
            dio1,
            true,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(tertiary_pin_dropdown(
            "sx1280-rst",
            ctx.t("复位引脚 (RST)", "Reset (RST)"),
            b,
            rst,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(dropdown_select(
            &dd_key,
            ctx.t("中心频点", "Center Frequency"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(dd_key.as_str()),
            ctx.p,
            move |s, val| {
                let mhz = val
                    .split_whitespace()
                    .next()
                    .and_then(|x| x.parse::<u32>().ok())
                    .unwrap_or(2440);
                s.set_editor_freq_mhz(id, mhz);
            },
        ))
}
