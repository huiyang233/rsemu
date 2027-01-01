//! SSD1306 OLED (128×64 monochrome I2C display) component card & property editor.

use std::collections::HashMap;

use rune::{El, ImageFilter, col, el, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_pill};
use crate::sim_host::{OLED_HEIGHT, OLED_WIDTH};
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
    let scale = 2.0_f32;
    let screen = el()
        .key(format!("oled-screen-{}", b.id))
        .size(OLED_WIDTH as f32 * scale, OLED_HEIGHT as f32 * scale)
        .radius(4.0)
        .pixels(&s.oled_pixels)
        .image_filter(ImageFilter::Nearest);

    let addr = b.address.unwrap_or(0x3C);
    let bus = b.bus.as_deref().unwrap_or("I2C1");
    let scl = b.pin.as_deref().unwrap_or("-");
    let sda = b.secondary_pin.as_deref().unwrap_or("-");

    let inner = col()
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
        .child(col().padding(6.0).radius(6.0).fill(p.bezel).child(screen))
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text(format!("SCL {scl} · SDA {sda}"))
                        .font(mono(9.5, 500.0))
                        .color(p.text_muted),
                )
                .child(text("128×64").font(mono(9.5, 500.0)).color(p.text_muted)),
        );

    component_frame(
        b.id,
        290.0,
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
    let p = ctx.p;
    let addr = b.address.unwrap_or(0x3C);
    let cur_addr = format!("0x{addr:02X}");
    let id = b.id;
    let dd_key = format!("oled-addr-{id}");
    let is_open = s.open_dropdown.as_deref() == Some(dd_key.as_str());
    let addr_opts = vec![("0x3C".to_string(), None), ("0x3D".to_string(), None)];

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
            &dd_key,
            ctx.t("I2C 从机地址 (7-bit)", "I2C 7-bit Address"),
            &cur_addr,
            &addr_opts,
            is_open,
            p,
            move |s, val| {
                let parsed = if val == "0x3D" { 0x3D } else { 0x3C };
                s.set_editor_address(id, parsed);
            },
        ))
        .child(
            text(ctx.t("分辨率: 128×64 单色点阵屏", "Resolution: 128×64 monochrome"))
                .font(sans(10.5, 400.0))
                .color(p.text_muted),
        )
}
