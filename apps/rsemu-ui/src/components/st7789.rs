//! ST7789 / ILI9341 SPI TFT color LCD component card (live RGB565 framebuffer) & property editor.

use std::collections::HashMap;

use rune::{Color, El, ImageFilter, col, el, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{
    bus_dropdown, component_frame, pin_dropdown, pin_pill, tertiary_pin_dropdown,
};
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
    let w = if b.width == 0 { 240 } else { b.width };
    let h = if b.height == 0 { 320 } else { b.height };
    let bus = b.bus.as_deref().unwrap_or("SPI2");
    let cs = b.pin.as_deref().unwrap_or("-");
    let dc = b.secondary_pin.as_deref().unwrap_or("-");
    let rst = b.tertiary_pin.as_deref().unwrap_or("-");

    // Preserve display aspect ratio (e.g. 240x320 -> 180x240, 240x240 -> 180x180)
    let disp_w: f32 = 180.0;
    let disp_h: f32 = (disp_w * (f32::from(h) / f32::from(w))).clamp(120.0, 240.0);

    let screen = col()
        .w(disp_w + 8.0)
        .h(disp_h + 8.0)
        .center()
        .radius(6.0)
        .fill(p.bezel)
        .border(2.0, Color::srgb(0x1E293B))
        .child(
            el().key(format!("tft-screen-{}", b.id))
                .size(disp_w, disp_h)
                .radius(4.0)
                .pixels(&s.tft_pixels)
                .image_filter(ImageFilter::Linear),
        );

    let inner = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                .child(pin_pill(&format!("{bus} · {w}×{h}"), ctx)),
        )
        .child(row().w_full().justify_center().child(screen))
        .child(
            text(format!("CS {cs} · DC {dc} · RST {rst}"))
                .font(mono(9.0, 400.0))
                .color(p.text_muted),
        );

    component_frame(
        b.id,
        214.0,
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
    let cs = b
        .pin
        .as_deref()
        .unwrap_or(if is_riscv { "GPIO10" } else { "PB0" });
    let dc = b
        .secondary_pin
        .as_deref()
        .unwrap_or(if is_riscv { "GPIO4" } else { "PB1" });
    let rst = b
        .tertiary_pin
        .as_deref()
        .unwrap_or(if is_riscv { "GPIO5" } else { "PB2" });
    let w = if b.width == 0 { 240 } else { b.width };
    let h = if b.height == 0 { 320 } else { b.height };
    let res_key = format!("tft-res-{id}");
    let cur_res = if h == 320 {
        "240×320 (ILI9341)"
    } else {
        "240×240 (ST7789)"
    };
    let res_opts = vec![
        ("240×320 (ILI9341)".to_string(), None),
        ("240×240 (ST7789)".to_string(), None),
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
        .child(dropdown_select(
            &res_key,
            ctx.t("屏幕型号与分辨率", "Panel & Resolution"),
            cur_res,
            &res_opts,
            s.open_dropdown.as_deref() == Some(res_key.as_str()),
            ctx.p,
            move |s, val| {
                let next_h = if val.starts_with("240×320") {
                    320
                } else {
                    240
                };
                s.set_editor_dimensions(id, w, next_h);
            },
        ))
        .child(pin_dropdown(
            "tft-cs",
            ctx.t("CS 片选引脚", "CS Chip Select"),
            b,
            cs,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(pin_dropdown(
            "tft-dc",
            ctx.t("D/C 数据命令引脚", "D/C Data/Command"),
            b,
            dc,
            true,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(tertiary_pin_dropdown(
            "tft-rst",
            ctx.t("RST 复位引脚", "RST Reset Pin"),
            b,
            rst,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
}
