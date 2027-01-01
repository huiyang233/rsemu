//! KY-040 Quadrature Rotary Encoder (`CLK` / `DT` / `SW`) component card & property editor.

use std::collections::HashMap;

use rune::{Cursor, El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{component_frame, pin_dropdown, pin_pill, tertiary_pin_dropdown};
use crate::view::theme::{UiCtx, dropdown_select, mono, sans};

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
    let clk = b.pin.as_deref().unwrap_or("-");
    let dt = b.secondary_pin.as_deref().unwrap_or("-");
    let sw = b.tertiary_pin.as_deref().unwrap_or("-");
    let pos = s
        .host
        .as_ref()
        .and_then(|h| h.encoder_pos.get(&id).copied())
        .unwrap_or(0);

    let make_btn = |key: String, label: &str, accent: bool| {
        row()
            .key(key)
            .grow(1.0)
            .h(28.0)
            .center()
            .radius(6.0)
            .fill(if accent { p.accent } else { p.control })
            .hover_fill(if accent {
                p.accent.alpha(0.88)
            } else {
                p.hover
            })
            .child(
                text(label)
                    .font(mono(10.5, 700.0))
                    .color(if accent { p.accent_fg } else { p.text })
                    .single_line(),
            )
    };

    let mut ccw_btn = make_btn(format!("enc-ccw-{id}"), "↺ -1", false);
    let mut sw_btn = make_btn(format!("enc-sw-{id}"), ctx.t("确认", "SW"), true);
    let mut cw_btn = make_btn(format!("enc-cw-{id}"), "↻ +1", false);

    if interactive {
        ccw_btn = ccw_btn
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| s.rotate_encoder(id, -1));
        sw_btn = sw_btn
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| s.press_encoder_sw(id));
        cw_btn = cw_btn
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| s.rotate_encoder(id, 1));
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
                .child(pin_pill(&format!("POS {pos:+}"), ctx)),
        )
        .child(
            row()
                .w_full()
                .gap(5.0)
                .child(ccw_btn)
                .child(sw_btn)
                .child(cw_btn),
        )
        .child(
            text(format!("CLK {clk} · DT {dt} · SW {sw}"))
                .font(mono(9.0, 400.0))
                .color(p.text_muted),
        );

    component_frame(
        b.id,
        216.0,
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
    let clk = b
        .pin
        .as_deref()
        .unwrap_or(if is_riscv { "GPIO18" } else { "PB0" });
    let dt = b
        .secondary_pin
        .as_deref()
        .unwrap_or(if is_riscv { "GPIO19" } else { "PB1" });
    let sw = b
        .tertiary_pin
        .as_deref()
        .unwrap_or(if is_riscv { "GPIO20" } else { "PB2" });
    let pull_key = format!("enc-pull-{id}");
    let up = ctx
        .t("内部上拉 (低有效)", "Pull-Up (Active-Low)")
        .to_string();
    let dn = ctx.t("内部下拉", "Pull-Down").to_string();
    let cur = if b.pull_up { up.clone() } else { dn.clone() };
    let opts = vec![(up.clone(), None), (dn, None)];

    col()
        .w_full()
        .gap(8.0)
        .child(pin_dropdown(
            "enc-clk",
            ctx.t("CLK 时钟引脚", "CLK Pin"),
            b,
            clk,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(pin_dropdown(
            "enc-dt",
            ctx.t("DT 方向引脚", "DT Pin"),
            b,
            dt,
            true,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(tertiary_pin_dropdown(
            "enc-sw",
            ctx.t("SW 按键引脚", "SW Switch Pin"),
            b,
            sw,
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
        .child(
            text(ctx.t(
                "KY-040 正交编码器 + 中心按压开关",
                "KY-040 quadrature encoder + switch",
            ))
            .font(sans(10.0, 400.0))
            .color(p.text_muted),
        )
}
