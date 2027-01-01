//! LED indicator component card & property editor (color + polarity + GPIO pin).

use std::collections::HashMap;

use rune::tok::motion;
use rune::{Color, El, col, el, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{component_frame, pin_dropdown, pin_pill};
use crate::view::theme::{UiCtx, dropdown_select, mono};

fn led_color(name: &str, p: &crate::view::theme::Palette) -> Color {
    match name {
        "red" => p.red,
        "amber" => p.amber,
        "blue" => p.accent,
        _ => p.green,
    }
}

pub fn render_card(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let lit_color = led_color(&b.color, p);
    let is_on = s.host.as_ref().is_some_and(|h| h.telemetry.led_on);
    let pin = b.pin.as_deref().unwrap_or("-");

    let bulb = el()
        .key(format!("led-bulb-{}", b.id))
        .size(22.0, 22.0)
        .radius(11.0)
        .fill(if is_on { lit_color } else { p.control })
        .border(2.0, if is_on { lit_color } else { p.border })
        .motion(motion::SNAPPY);

    let inner = col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(pin, ctx)),
        )
        .child(
            row().w_full().center_y().gap(10.0).child(bulb).child(
                text(if is_on { "ON" } else { "OFF" })
                    .font(mono(11.5, 700.0))
                    .color(if is_on { lit_color } else { p.text_muted }),
            ),
        );

    component_frame(
        b.id,
        138.0,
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
    let p = ctx.p;
    let id = b.id;
    let pin = b.pin.as_deref().unwrap_or("PA1");
    let color_key = format!("led-color-{id}");
    let pol_key = format!("led-pol-{id}");

    let color_opts = vec![
        ("green".to_string(), None),
        ("red".to_string(), None),
        ("amber".to_string(), None),
        ("blue".to_string(), None),
    ];
    let cur_color = if b.color.is_empty() {
        "green"
    } else {
        &b.color
    };

    let hi = ctx.t("高电平点亮", "Active High").to_string();
    let lo = ctx.t("低电平点亮", "Active Low").to_string();
    let cur_pol = if b.active_high {
        hi.clone()
    } else {
        lo.clone()
    };
    let pol_opts = vec![(hi.clone(), None), (lo, None)];

    col()
        .w_full()
        .gap(8.0)
        .child(pin_dropdown(
            "led-pin",
            ctx.t("控制引脚 (GPIO)", "GPIO Pin"),
            b,
            pin,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(dropdown_select(
            &color_key,
            ctx.t("灯珠颜色", "LED Color"),
            cur_color,
            &color_opts,
            s.open_dropdown.as_deref() == Some(color_key.as_str()),
            p,
            move |s, c| s.set_editor_color(id, c),
        ))
        .child(dropdown_select(
            &pol_key,
            ctx.t("有效极性", "Polarity"),
            &cur_pol,
            &pol_opts,
            s.open_dropdown.as_deref() == Some(pol_key.as_str()),
            p,
            move |s, val| s.set_editor_active_high(id, val == hi),
        ))
}
