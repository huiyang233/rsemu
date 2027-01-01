//! `SoC` section: pure chip JSON library manager (search, add, edit, validate, delete).

use rune::{Cursor, El, ScrollSpec, col, row, spacer, text, text_input};

use crate::AppState;
use crate::catalog::filter_catalog;
use crate::view::theme::{UiCtx, action_btn, badge, mono, sans, section_title, small_btn};

pub fn soc_library_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let matches = filter_catalog(&s.catalog, &s.soc_search_input.text);

    let mut list = col().w_full().gap(4.0);
    for entry in matches.iter().take(60) {
        let name = entry.name.clone();
        let active = s.selected_soc_edit_name == entry.name;
        list = list.child(
            row()
                .key(format!("soc-lib-{}", entry.name))
                .w_full()
                .h(28.0)
                .px(8.0)
                .center_y()
                .justify_between()
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .fill(if active { p.accent_bg } else { p.terminal })
                .border(1.0, if active { p.border_active } else { p.border })
                .hover_fill(p.hover)
                .on_press(move |s: &mut AppState| s.open_soc_in_editor(&name))
                .child(
                    text(&entry.name)
                        .font(mono(10.5, if active { 700.0 } else { 400.0 }))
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

    let left_col = col()
        .w(236.0)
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
                .child(section_title(ctx.t("芯片清单", "SOC CATALOG"), p))
                .child(badge(
                    &format!("{}", s.catalog.len()),
                    p.accent,
                    p.accent_bg,
                    p.border_active,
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
                        .placeholder(
                            ctx.t("搜索 stm32 / esp32...", "Search stm32 / esp32..."),
                            p.text_muted,
                        )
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

    let confirm_label = if s.confirm_delete_soc {
        ctx.t("确认删除!", "Confirm Delete!")
    } else {
        ctx.t("删除", "Delete")
    };

    let editor_header = row()
        .w_full()
        .center_y()
        .gap(6.0)
        .flex_wrap()
        .child(section_title(
            ctx.t("芯片 JSON 配置", "SOC JSON MANIFEST"),
            p,
        ))
        .child(spacer())
        .child(action_btn(
            "soc-new",
            ctx.t("+ 新增芯片", "+ New SoC"),
            false,
            p,
            |s: &mut AppState| s.new_soc_draft(),
        ))
        .child(action_btn(
            "soc-save",
            ctx.t("校验并保存", "Validate & Save"),
            true,
            p,
            |s: &mut AppState| s.save_soc_draft(),
        ))
        .child(small_btn(
            "soc-delete",
            confirm_label,
            false,
            true,
            p,
            |s: &mut AppState| s.delete_selected_soc(),
        ));

    let meta_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(ctx.t("型号:", "Name:"))
                .font(sans(11.5, 500.0))
                .color(p.text_muted),
        )
        .child(
            row()
                .w(160.0)
                .h(26.0)
                .px(8.0)
                .radius(5.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.soc_name_input, mono(11.0, 500.0).lh(18.0))
                        .key("soc-name-input")
                        .label("SoC Name")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("stm32f4xx_custom", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.soc_name_input),
                ),
        )
        .child(
            text(ctx.t("系列:", "Family:"))
                .font(sans(11.5, 500.0))
                .color(p.text_muted),
        )
        .child(
            row()
                .w(110.0)
                .h(26.0)
                .px(8.0)
                .radius(5.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.soc_family_input, mono(11.0, 500.0).lh(18.0))
                        .key("soc-family-input")
                        .label("SoC Family")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("stm32f4", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.soc_family_input),
                ),
        );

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
        .child(editor_header)
        .child(meta_row)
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
                        .placeholder(ctx.t("在此编辑芯片 JSON...", "Edit SoC JSON here..."), p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.soc_json_input),
                ),
        )
        .child(
            text(ctx.t(
                "保存前自动通过 SocBuilder::load_config_str 校验 Schema，写入 configs/soc/<系列>/<型号>.json。",
                "Validated via SocBuilder::load_config_str before saving to configs/soc/<family>/<name>.json.",
            ))
            .font(sans(10.5, 400.0))
            .color(p.text_muted),
        );

    row()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .child(left_col)
        .child(editor_col)
}
