//! Tactile Push Button component card & property editor.

use std::collections::HashMap;

use rune::{Cursor, El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{component_frame, pin_dropdown, pin_pill};
use crate::view::theme::{UiCtx, dropdown_select, mono};

pub fn render_card(
    b: &PeripheralBinding,
    s: &AppState,
    ctx: &UiCtx<'_>,
    selected: bool,
    interactive: bool,
    has_conflict: bool,
) -> El {
    let p = ctx.p;
    let id = b.id;
    let held = s.host.as_ref().is_some_and(|h| {
        h.button_states
            .get(&id)
            .copied()
            .unwrap_or(h.button_pressed)
    });
    let pin = b.pin.as_deref().unwrap_or("-");

    let mut cap = row()
        .key(format!("btn-cap-{}", b.id))
        .w_full()
        .h(30.0)
        .center()
        .radius(6.0)
        .fill(if held { p.amber } else { p.control })
        .child(
            text(if held {
                ctx.t("已按下", "HELD")
            } else {
                ctx.t("未按下", "UP")
            })
            .font(mono(10.5, 700.0))
            .color(if held { p.accent_fg } else { p.text }),
        );
    if interactive {
        cap = cap
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| s.toggle_button_by_id(id));
    }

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
        .child(cap);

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
    let pin = b.pin.as_deref().unwrap_or("PA2");
    let pull_key = format!("btn-pull-{id}");
    let up = ctx.t("内部上拉", "Pull-Up").to_string();
    let dn = ctx.t("内部下拉", "Pull-Down").to_string();
    let cur = if b.pull_up { up.clone() } else { dn.clone() };
    let opts = vec![(up.clone(), None), (dn, None)];

    col()
        .w_full()
        .gap(8.0)
        .child(pin_dropdown(
            "btn-pin",
            ctx.t("输入引脚 (GPIO)", "GPIO Pin"),
            b,
            pin,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(dropdown_select(
            &pull_key,
            ctx.t("上下拉电阻", "Pull Mode"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(pull_key.as_str()),
            p,
            move |s, val| s.set_editor_pull_up(id, val == up),
        ))
}
