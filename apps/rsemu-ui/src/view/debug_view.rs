//! Debugger view: live disassembly with clickable breakpoints, memory hexdump, and fault card.

use rune::{Cursor, El, ScrollSpec, col, el, row, spacer, text, text_input};

use crate::AppState;
use crate::view::theme::{Palette, mono, sans, section_title, small_btn};

pub fn debug_panel(s: &AppState, p: &Palette) -> El {
    let mut root = col().w_full().grow(1.0).min_h(0.0).gap(10.0);

    // Fault diagnostic banner when execution faults
    if let Some(fault) = s.host.as_ref().and_then(|h| h.telemetry.fault.as_ref()) {
        root = root.child(
            col()
                .w_full()
                .padding(10.0)
                .radius(8.0)
                .fill(p.red_bg)
                .border(1.0, p.red)
                .gap(4.0)
                .child(
                    text(format!(
                        "FAULT @ 0x{:08X} (SP 0x{:08X})",
                        fault.pc, fault.sp
                    ))
                    .font(mono(11.5, 700.0))
                    .color(p.red),
                )
                .child(
                    text(&fault.message)
                        .font(mono(10.5, 500.0))
                        .color(p.text)
                        .wrap(),
                )
                .child(
                    text(&fault.hint)
                        .font(sans(11.0, 400.0))
                        .color(p.text_dim)
                        .wrap(),
                ),
        );
    }

    root = root.child(disasm_card(s, p));
    root = root.child(memory_card(s, p));
    root
}

fn disasm_card(s: &AppState, p: &Palette) -> El {
    let pc = s.host.as_ref().map_or(0, |h| h.telemetry.pc & !1);
    let sym_raw = s
        .host
        .as_ref()
        .and_then(|h| h.telemetry.active_symbol.as_deref())
        .unwrap_or("(no symbol)");
    let sym = short_symbol(sym_raw, 34);

    let mut rows = col().w_full().gap(2.0);
    if let Some(host) = &s.host {
        let lines = host.disassembly(12);
        if lines.is_empty() {
            rows = rows.child(
                text("(unable to read instructions at PC)")
                    .font(mono(11.0, 400.0))
                    .color(p.text_muted),
            );
        }
        for line in lines {
            let is_pc = line.addr == pc;
            let has_bp = host
                .breakpoints
                .iter()
                .any(|b| b.addr == line.addr && b.enabled);
            let addr = line.addr;
            let label = line.symbol.clone();
            let row_el = row()
                .key(format!("disasm-{addr:08x}"))
                .w_full()
                .h(23.0)
                .px(8.0)
                .center_y()
                .gap(8.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .fill(if is_pc { p.accent_bg } else { p.terminal })
                .hover_fill(if is_pc { p.accent_bg } else { p.hover })
                .on_press(move |s: &mut AppState| s.toggle_breakpoint(addr, label.clone()))
                .child(
                    el().size(8.0, 8.0)
                        .radius(4.0)
                        .fill(if has_bp { p.red } else { p.elevated })
                        .border(1.0, if has_bp { p.red } else { p.border }),
                )
                .child(
                    text(format!("0x{:08X}", line.addr))
                        .font(mono(10.5, 600.0))
                        .color(if is_pc { p.accent } else { p.text_muted }),
                )
                .child(
                    text(format!("{:<11}", line.bytes_hex))
                        .font(mono(10.0, 400.0))
                        .color(p.text_muted)
                        .single_line(),
                )
                .child(
                    text(&line.mnemonic)
                        .font(mono(10.5, if is_pc { 700.0 } else { 400.0 }))
                        .color(if is_pc { p.text } else { p.text_dim })
                        .single_line(),
                )
                .child(spacer())
                .child(
                    text(line.symbol.as_deref().unwrap_or(""))
                        .font(mono(10.0, 600.0))
                        .color(p.green)
                        .single_line(),
                );
            rows = rows.child(row_el);
        }
    }

    col()
        .w_full()
        .grow(1.1)
        .min_h(0.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(section_title("DISASSEMBLY (CLICK LINE FOR BREAKPOINT)", p))
                .child(
                    text(sym)
                        .font(mono(10.5, 600.0))
                        .color(p.accent)
                        .single_line(),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        )
}

fn memory_card(s: &AppState, p: &Palette) -> El {
    let mut jumps = row().w_full().gap(5.0).center_y().flex_wrap();
    if let Some(host) = &s.host {
        for reg in host.mem_regions.iter().take(4) {
            let start = reg.start;
            let active = s.mem_view_addr == start;
            jumps = jumps.child(small_btn(
                format!("mem-jump-{}", reg.name),
                &format!("{} 0x{:X}", reg.name, start >> 16),
                active,
                false,
                p,
                move |s: &mut AppState| s.set_mem_addr(start),
            ));
        }
    }
    jumps = jumps.child(spacer());
    jumps = jumps.child(
        row()
            .w(150.0)
            .h(24.0)
            .px(6.0)
            .radius(5.0)
            .fill(p.terminal)
            .border(1.0, p.border)
            .center_y()
            .child(
                text_input(&s.mem_addr_input, mono(10.5, 400.0).lh(18.0))
                    .key("mem-addr-input")
                    .label("Memory address hex")
                    .single_line()
                    .grow(1.0)
                    .color(p.text)
                    .placeholder("0x20000000", p.text_muted)
                    .on_edit(|s: &mut AppState| &mut s.mem_addr_input)
                    .on_submit(|s: &mut AppState, _| s.jump_mem_from_input()),
            ),
    );
    jumps = jumps.child(small_btn(
        "mem-go",
        "Go",
        true,
        false,
        p,
        |s: &mut AppState| {
            s.jump_mem_from_input();
        },
    ));

    col()
        .w_full()
        .grow(0.9)
        .min_h(0.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title("MEMORY HEX VIEW", p))
        .child(jumps)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(8.0)
                .radius(6.0)
                .fill(p.terminal)
                .border(1.0, p.border)
                .scroll(ScrollSpec::default())
                .child(
                    text(&s.cached_hexdump)
                        .font(mono(10.5, 400.0))
                        .color(p.text_dim),
                ),
        )
}

fn short_symbol(sym: &str, max_chars: usize) -> String {
    if sym.chars().count() <= max_chars {
        return sym.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let tail: String = sym
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}
