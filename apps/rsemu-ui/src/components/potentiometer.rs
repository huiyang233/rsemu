//! ADC Potentiometer component card & property editor.

use std::collections::HashMap;

use rune::{El, col, el, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_pill};
use crate::view::theme::{UiCtx, mono, small_btn};

pub fn render_card(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let val = s.host.as_ref().map_or(2048, |h| h.adc_value);
    let frac = (f32::from(val) / 4095.0).clamp(0.02, 1.0);
    let pin = b.pin.as_deref().unwrap_or("PA0");

    let bar = row()
        .w_full()
        .h(8.0)
        .radius(4.0)
        .fill(p.control)
        .child(el().w_frac(frac).h_full().radius(4.0).fill(p.accent));

    let mut inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(pin, ctx)),
        )
        .child(bar)
        .child(
            row().w_full().center_y().justify_between().child(
                text(format!("{val} / 4095"))
                    .font(mono(10.0, 600.0))
                    .color(p.accent),
            ),
        );

    if interactive {
        inner = inner.child(
            row()
                .w_full()
                .gap(4.0)
                .child(small_btn(
                    "adc-dn",
                    "−512",
                    false,
                    false,
                    p,
                    |s: &mut AppState| s.adjust_adc(-512),
                ))
                .child(small_btn(
                    "adc-up",
                    "+512",
                    false,
                    false,
                    p,
                    |s: &mut AppState| s.adjust_adc(512),
                )),
        );
    }

    component_frame(
        b.id,
        154.0,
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
    col().w_full().gap(8.0).child(bus_dropdown(
        b,
        ctx.t("ADC 通道与引脚", "ADC Bus & Pin"),
        is_riscv,
        s,
        ctx,
    ))
}
