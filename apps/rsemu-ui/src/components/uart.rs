//! UART serial console interface component card & property editor.

use std::collections::HashMap;

use rune::{El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_pill};
use crate::view::theme::{UiCtx, dropdown_select, mono};

pub fn render_card(
    b: &PeripheralBinding,
    _s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let bus = b.bus.as_deref().unwrap_or("USART1");
    let tx = b.pin.as_deref().unwrap_or("-");
    let rx = b.secondary_pin.as_deref().unwrap_or("-");
    let baud = if b.baud == 0 { 115_200 } else { b.baud };

    let inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(bus, ctx)),
        )
        .child(
            text(format!("TX {tx} · RX {rx}"))
                .font(mono(10.0, 500.0))
                .color(p.text_dim),
        )
        .child(
            text(format!("{baud} bps"))
                .font(mono(9.5, 500.0))
                .color(p.text_muted),
        );

    component_frame(
        b.id,
        162.0,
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
    let key = format!("uart-baud-{id}");
    let cur = format!("{}", if b.baud == 0 { 115_200 } else { b.baud });
    let opts = vec![
        ("9600".to_string(), None),
        ("57600".to_string(), None),
        ("115200".to_string(), None),
        ("921600".to_string(), None),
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
            &key,
            ctx.t("波特率 (bps)", "Baud Rate"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(key.as_str()),
            ctx.p,
            move |s, val| {
                if let Ok(baud) = val.parse::<u32>() {
                    s.set_editor_baud(id, baud);
                }
            },
        ))
}
