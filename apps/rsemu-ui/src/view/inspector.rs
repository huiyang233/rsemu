//! Right-hand inspector: full core registers (with change highlight) and live SVD bitfield editor.

use rune::{El, ScrollSpec, col, row, text};

use crate::AppState;
use crate::view::theme::{Palette, mono, sans, section_title, small_btn};

pub fn inspector_panel(s: &AppState, p: &Palette) -> El {
    col()
        .w(292.0)
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .child(regs_card(s, p))
        .child(svd_bitfield_card(s, p))
}

fn regs_card(s: &AppState, p: &Palette) -> El {
    let mut grid = col().w_full().gap(4.0);
    if let Some(host) = &s.host {
        for pair in host.telemetry.core_regs.chunks(2) {
            let mut r = row().w_full().gap(4.0);
            for reg in pair {
                r = r.child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .h(24.0)
                        .px(6.0)
                        .center_y()
                        .justify_between()
                        .radius(4.0)
                        .fill(if reg.changed { p.accent_bg } else { p.terminal })
                        .border(
                            1.0,
                            if reg.changed {
                                p.border_active
                            } else {
                                p.border
                            },
                        )
                        .child(text(reg.name).font(mono(9.5, 600.0)).color(if reg.changed {
                            p.accent
                        } else {
                            p.text_muted
                        }))
                        .child(
                            text(format!("{:08X}", reg.value))
                                .font(mono(10.0, 600.0))
                                .color(if reg.changed { p.accent } else { p.text }),
                        ),
                );
            }
            grid = grid.child(r);
        }
    }

    col()
        .w_full()
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title("CORE REGISTERS", p))
        .child(grid)
}

fn svd_bitfield_card(s: &AppState, p: &Palette) -> El {
    let mut body = col().w_full().gap(6.0);

    if let Some(host) = &s.host
        && let Some(svd) = &host.svd
        && let Some(periph) = svd
            .peripherals
            .iter()
            .find(|x| x.name == s.selected_svd_periph)
            .or_else(|| svd.peripherals.first())
        && let Some(reg) = periph
            .registers
            .iter()
            .find(|r| r.name == s.selected_svd_reg)
            .or_else(|| periph.registers.first())
    {
        let addr = reg.address;
        let val = s.cached_svd_val;
        body = body.child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    text(format!("{} → {}", periph.name, reg.name))
                        .font(mono(11.0, 700.0))
                        .color(p.text)
                        .single_line(),
                )
                .child(
                    text(format!("0x{val:08X}"))
                        .font(mono(11.0, 700.0))
                        .color(p.accent),
                ),
        );
        body = body.child(
            text(format!(
                "Addr: 0x{addr:08X} · Reset: 0x{:08X}",
                reg.reset_value
            ))
            .font(mono(9.5, 400.0))
            .color(p.text_muted),
        );

        // Interactive bit grid (low 16 bits in 2 crisp rows of 8 for immediate toggling).
        for row_idx in [1u8, 0u8] {
            let mut bit_row = row().w_full().gap(3.0).center_y();
            let hi = row_idx * 8 + 7;
            bit_row = bit_row.child(
                text(format!("{hi:02}"))
                    .font(mono(9.0, 500.0))
                    .color(p.text_muted),
            );
            for offset in (0..8u8).rev() {
                let bit = row_idx * 8 + offset;
                let on = ((val >> bit) & 1) != 0;
                bit_row = bit_row.child(small_btn(
                    format!("svd-bit-{bit}"),
                    if on { "1" } else { "0" },
                    on,
                    false,
                    p,
                    move |s: &mut AppState| s.toggle_svd_bit(addr, bit),
                ));
            }
            body = body.child(bit_row);
        }

        // Quick register selector chips inside this peripheral
        let mut reg_chips = row().w_full().gap(4.0).flex_wrap();
        for r in periph.registers.iter().take(12) {
            let active = r.name == reg.name;
            let rname = r.name.clone();
            let pname = periph.name.clone();
            reg_chips = reg_chips.child(small_btn(
                format!("svd-reg-{}", r.name),
                &r.name,
                active,
                false,
                p,
                move |s: &mut AppState| s.select_svd_register(&pname, &rname),
            ));
        }
        body = body.child(reg_chips);
    } else if s.host.as_ref().is_none_or(|h| h.svd.is_none()) {
        body = body.child(
            text("No SVD loaded for this SoC.")
                .font(sans(11.5, 400.0))
                .color(p.text_muted),
        );
    }

    col()
        .grow(1.0)
        .min_h(0.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title("SVD BITFIELD (CLICK TO TOGGLE)", p))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(body),
        )
}
