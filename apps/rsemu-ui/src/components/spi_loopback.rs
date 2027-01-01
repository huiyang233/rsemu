//! SPI Loopback slave component card & property editor.

use std::collections::HashMap;

use rune::{El, col, row, text};

use crate::AppState;
use crate::board::PeripheralBinding;
use crate::components::{bus_dropdown, component_frame, pin_dropdown, pin_pill};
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
    let bus = b.bus.as_deref().unwrap_or("SPI1");
    let cs = b.pin.as_deref().unwrap_or("-");
    let mask = if b.xor_mask == 0 { 0xFF } else { b.xor_mask };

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
            text(format!("CS {cs} · XOR 0x{mask:02X}"))
                .font(mono(10.0, 500.0))
                .color(p.text_dim),
        )
        .child(
            text(ctx.t("SPI 回环", "SPI Loopback"))
                .font(mono(9.5, 500.0))
                .color(p.text_muted),
        );

    component_frame(
        b.id,
        156.0,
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
    let cs = b.pin.as_deref().unwrap_or("PA4");
    let key = format!("spi-xor-{id}");
    let cur = format!("0x{:02X}", if b.xor_mask == 0 { 0xFF } else { b.xor_mask });
    let opts = vec![
        ("0xFF".to_string(), None),
        ("0x00".to_string(), None),
        ("0x55".to_string(), None),
        ("0xAA".to_string(), None),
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
            "spi-cs",
            ctx.t("片选引脚 (CS)", "Chip Select (CS)"),
            b,
            cs,
            false,
            is_riscv,
            s,
            ctx,
            conflicts,
        ))
        .child(dropdown_select(
            &key,
            ctx.t("回环异或掩码 (MISO = MOSI ^ mask)", "Loopback XOR Mask"),
            &cur,
            &opts,
            s.open_dropdown.as_deref() == Some(key.as_str()),
            ctx.p,
            move |s, val| {
                let hex = val.strip_prefix("0x").unwrap_or(&val);
                if let Ok(m) = u8::from_str_radix(hex, 16) {
                    s.set_editor_xor_mask(id, m);
                }
            },
        ))
}
