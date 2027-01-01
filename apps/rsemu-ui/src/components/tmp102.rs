//! TMP102 I2C temperature sensor component card & property editor.

use std::collections::HashMap;

use rune::{El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_pill};
use crate::view::theme::{UiCtx, dropdown_select, mono, small_btn};

pub fn render_card(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let bus = b.bus.as_deref().unwrap_or("I2C1");
    let addr = b.address.unwrap_or(0x48);
    let temp = s.host.as_ref().map_or(25.0_f32, |h| h.tmp102_temp_c);

    let mut inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(&format!("{bus} · 0x{addr:02X}"), ctx)),
        )
        .child(
            text(format!("{temp:.1} °C"))
                .font(mono(14.0, 700.0))
                .color(p.amber),
        );

    if interactive {
        inner = inner.child(
            row()
                .w_full()
                .gap(4.0)
                .child(small_btn(
                    "tmp-dn",
                    "−2°C",
                    false,
                    false,
                    p,
                    |s: &mut AppState| s.adjust_temp(-2.0),
                ))
                .child(small_btn(
                    "tmp-up",
                    "+2°C",
                    false,
                    false,
                    p,
                    |s: &mut AppState| s.adjust_temp(2.0),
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
    let id = b.id;
    let key = format!("tmp-addr-{id}");
    let cur = format!("0x{:02X}", b.address.unwrap_or(0x48));
    let opts = vec![
        ("0x48".to_string(), None),
        ("0x49".to_string(), None),
        ("0x4A".to_string(), None),
        ("0x4B".to_string(), None),
    ];

    col()
        .w_full()
        .gap(8.0)
        .child(bus_dropdown(
            b,
            ctx.t("I2C 总线与引脚", "I2C Bus & Pins"),
            is_riscv,
            s,
            ctx,
        ))
        .child(dropdown_select(
            &key,
            ctx.t("I2C 从机地址 (7-bit)", "I2C 7-bit Address"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(key.as_str()),
            ctx.p,
            move |s, val| {
                let hex = val.strip_prefix("0x").unwrap_or(&val);
                if let Ok(a) = u8::from_str_radix(hex, 16) {
                    s.set_editor_address(id, a);
                }
            },
        ))
}
