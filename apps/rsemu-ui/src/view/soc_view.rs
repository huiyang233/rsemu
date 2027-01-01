//! `SoC` section: vendor-grouped collapsible chip catalog + JSON import + edit/delete.
//! Uses light/dark semantic surfaces (`elevated`/`panel`), never dark terminal colors for list items.

use rune::{Cursor, El, ScrollSpec, col, row, spacer, text, text_input};

use crate::AppState;
use crate::catalog::filter_catalog;
use crate::view::theme::{UiCtx, badge, danger_btn, mono, primary_btn, sans, section_title};

const VENDORS: [&str; 3] = ["ST (STM32)", "Espressif (ESP32)", "Other"];

pub fn soc_library_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let matches = filter_catalog(&s.catalog, &s.soc_search_input.text);
    let searching = !s.soc_search_input.text.trim().is_empty();

    let mut list = col().w_full().gap(5.0);
    for vendor in VENDORS {
        let items: Vec<_> = matches.iter().filter(|e| e.vendor() == vendor).collect();
        if items.is_empty() {
            continue;
        }
        let collapsed = !searching && s.collapsed_vendors.contains(vendor);
        let vendor_key = vendor.to_string();

        let group_hdr = row()
            .key(format!("soc-vendor-{vendor}"))
            .w_full()
            .h(26.0)
            .px(8.0)
            .center_y()
            .justify_between()
            .radius(5.0)
            .cursor(Cursor::Pointer)
            .fill(p.control)
            .hover_fill(p.hover)
            .on_press(move |s: &mut AppState| s.toggle_vendor_group(&vendor_key))
            .child(
                row()
                    .center_y()
                    .gap(6.0)
                    .child(
                        text(if collapsed { "▸" } else { "▾" })
                            .font(mono(10.0, 700.0))
                            .color(p.text_muted),
                    )
                    .child(text(vendor).font(sans(11.5, 600.0)).color(p.text)),
            )
            .child(badge(&format!("{}", items.len()), p.text_dim, p.panel));

        list = list.child(group_hdr);

        if !collapsed {
            for entry in items.iter().take(80) {
                let name = entry.name.clone();
                let active = s.selected_soc_edit_name == entry.name;
                list = list.child(
                    row()
                        .key(format!("soc-lib-{}", entry.name))
                        .w_full()
                        .h(26.0)
                        .pl(18.0)
                        .pr(8.0)
                        .center_y()
                        .justify_between()
                        .radius(5.0)
                        .cursor(Cursor::Pointer)
                        .fill(if active { p.accent_bg } else { p.elevated })
                        .hover_fill(if active { p.accent_bg } else { p.hover })
                        .on_press(move |s: &mut AppState| s.open_soc_in_editor(&name))
                        .child(
                            text(&entry.name)
                                .font(mono(10.5, if active { 700.0 } else { 500.0 }))
                                .color(if active { p.accent } else { p.text })
                                .single_line(),
                        )
                        .child(
                            text(&entry.family)
                                .font(mono(9.5, 400.0))
                                .color(p.text_muted)
                                .single_line(),
                        ),
                );
            }
        }
    }

    let left_col = col()
        .w(248.0)
        .h_full()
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
                .child(section_title(ctx.t("芯片库", "SOC CATALOG"), p))
                .child(badge(
                    &format!("{}", s.catalog.len()),
                    p.accent,
                    p.accent_bg,
                )),
        )
        .child(
            row()
                .w_full()
                .h(28.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.soc_search_input, mono(11.0, 400.0).lh(18.0))
                        .key("soc-lib-search")
                        .label("Search SoC")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder(ctx.t("搜索芯片型号...", "Search SoC..."), p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.soc_search_input),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        );

    let import_bar = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h(28.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.soc_import_path_input, mono(10.5, 400.0).lh(18.0))
                        .key("soc-import-path")
                        .label("Import SoC JSON path")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder(
                            ctx.t(
                                "输入或拖放 .json 文件路径导入芯片...",
                                "Drop or paste SoC .json path to import...",
                            ),
                            p.text_muted,
                        )
                        .on_edit(|s: &mut AppState| &mut s.soc_import_path_input)
                        .on_submit(|s: &mut AppState, _| s.import_soc_from_input()),
                ),
        )
        .child(primary_btn(
            "soc-import-btn",
            ctx.t("导入 JSON", "Import JSON"),
            p,
            |s: &mut AppState| s.import_soc_from_input(),
        ));

    let editor_header = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(section_title(
            if s.selected_soc_edit_name.is_empty() {
                ctx.t("芯片 JSON", "SOC JSON")
            } else {
                &s.selected_soc_edit_name
            },
            p,
        ))
        .child(spacer())
        .child(primary_btn(
            "soc-save",
            ctx.t("保存修改", "Save"),
            p,
            |s: &mut AppState| s.save_soc_draft(),
        ))
        .child(danger_btn(
            "soc-delete",
            if s.confirm_delete_soc {
                ctx.t("确认删除", "Confirm Delete")
            } else {
                ctx.t("删除", "Delete")
            },
            s.confirm_delete_soc,
            p,
            |s: &mut AppState| s.delete_selected_soc(),
        ));

    let editor_col = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(import_bar)
        .child(editor_header)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(10.0)
                .radius(6.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .scroll(ScrollSpec::default())
                .child(
                    text_input(&s.soc_json_input, mono(11.0, 400.0).lh(17.0))
                        .key("soc-json-editor")
                        .label("SoC JSON editor")
                        .w_full()
                        .color(p.text)
                        .on_edit(|s: &mut AppState| &mut s.soc_json_input),
                ),
        );

    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .child(left_col)
        .child(editor_col)
}
