//! Dedicated Plugins Manager dialog (installed & bundled plugins, enable/disable,
//! and local file installation via FileChooser — no marketplace).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use glcode_core::l10n::Localizer;
use glcode_plugin_api::{DapTransport, PanelLocation, PluginTier, RiskLevel};
use glcode_plugin_host::{HostError, PluginState, RegisteredPlugin};
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::{add_class, set_class};
use super::{panels, App};
use crate::icons::IconId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginFilter {
    All,
    Bundled,
    Installed,
    Enabled,
    Disabled,
}

#[derive(Debug, Clone)]
struct DialogBanner {
    is_error: bool,
    message: String,
}

struct PluginsDialogState {
    filter: PluginFilter,
    selected_id: Option<String>,
    banner: Option<DialogBanner>,
}

type RefreshSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// Opens the Plugins Manager dialog displaying all installed and bundled plugins,
/// with enable/disable toggles, detailed inspection, uninstall for user plugins,
/// and a local file picker button to install new plugins from disk.
pub(crate) fn show_plugins_dialog(app: &Rc<App>, initial_select_id: Option<&str>) {
    let (title, close_lbl, search_ph, install_lbl, install_hint) = {
        let wb = app.state.borrow();
        (
            wb.l10n.t("plugins-title"),
            wb.l10n.t("ui-close"),
            wb.l10n.t("plugins-search-placeholder"),
            wb.l10n.t("plugins-install-from-disk"),
            wb.l10n.t("plugins-install-hint"),
        )
    };

    let dialog = gtk::Dialog::with_buttons(
        Some(&title),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(&close_lbl, gtk::ResponseType::Close)],
    );
    dialog.set_default_size(980, 650);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(14);
    content.set_margin_end(14);
    content.set_margin_top(10);
    content.set_margin_bottom(8);

    let scale = app.window.scale_factor();

    // ------------------------------------------------------------------
    // Top bar: Search + Filter pills + Install from Disk button
    // ------------------------------------------------------------------
    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(&search_ph));
    search.set_hexpand(true);
    top_row.pack_start(&search, true, true, 0);

    let install_btn = gtk::Button::new();
    add_class(&install_btn, "glc-accent");
    install_btn.set_tooltip_text(Some(&install_hint));
    let install_inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let accent_fg = "#ffffff";
    install_inner.pack_start(
        &icon_image(IconId::Plus, accent_fg, 14, scale),
        false,
        false,
        0,
    );
    let install_text = gtk::Label::new(Some(&install_lbl));
    install_inner.pack_start(&install_text, false, false, 0);
    install_btn.add(&install_inner);
    top_row.pack_end(&install_btn, false, false, 0);
    content.pack_start(&top_row, false, false, 0);

    // Filter pills + summary count
    let filter_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let filter_specs: &[(PluginFilter, &'static str)] = &[
        (PluginFilter::All, "plugins-filter-all"),
        (PluginFilter::Bundled, "plugins-filter-bundled"),
        (PluginFilter::Installed, "plugins-filter-installed"),
        (PluginFilter::Enabled, "plugins-filter-enabled"),
        (PluginFilter::Disabled, "plugins-filter-disabled"),
    ];
    let filter_btns: Rc<Vec<(PluginFilter, &'static str, gtk::Button)>> = Rc::new(
        filter_specs
            .iter()
            .map(|&(flt, key)| {
                let btn = gtk::Button::with_label("");
                btn.set_relief(gtk::ReliefStyle::None);
                add_class(&btn, "glc-scope");
                add_class(&btn, "glc-small");
                filter_row.pack_start(&btn, false, false, 0);
                (flt, key, btn)
            })
            .collect(),
    );
    let summary_lbl = gtk::Label::new(None);
    add_class(&summary_lbl, "glc-muted");
    add_class(&summary_lbl, "glc-small");
    summary_lbl.set_halign(gtk::Align::End);
    filter_row.pack_end(&summary_lbl, false, false, 0);
    content.pack_start(&filter_row, false, false, 0);

    // ------------------------------------------------------------------
    // Inline status banner (install success / error / uninstall)
    // ------------------------------------------------------------------
    let banner_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    banner_box.set_no_show_all(true);
    let banner_lbl = gtk::Label::new(None);
    banner_lbl.set_halign(gtk::Align::Start);
    banner_lbl.set_line_wrap(true);
    banner_lbl.set_selectable(true);
    let banner_close = gtk::Button::new();
    banner_close.set_relief(gtk::ReliefStyle::None);
    add_class(&banner_close, "glc-icon");
    let muted_hex = app.state.borrow().theme.ui.text_muted.clone();
    banner_close.add(&icon_image(IconId::Close, &muted_hex, 13, scale));
    banner_box.pack_start(&banner_lbl, true, true, 0);
    banner_box.pack_end(&banner_close, false, false, 0);
    content.pack_start(&banner_box, false, false, 0);

    // ------------------------------------------------------------------
    // Main split view: left scrollable plugin list, right details inspector
    // ------------------------------------------------------------------
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_vexpand(true);
    paned.set_wide_handle(true);
    paned.set_position(370);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_activate_on_single_click(true);
    let list_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    list_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    list_scroll.set_vexpand(true);
    add_class(&list_scroll, "glc-plugin-list-frame");
    list_scroll.add(&list);
    paned.pack1(&list_scroll, false, false);

    let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    detail_box.set_margin_start(16);
    detail_box.set_margin_end(16);
    detail_box.set_margin_top(14);
    detail_box.set_margin_bottom(14);
    let detail_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    detail_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    detail_scroll.set_vexpand(true);
    add_class(&detail_scroll, "glc-plugin-detail-frame");
    detail_scroll.add(&detail_box);
    paned.pack2(&detail_scroll, true, false);

    content.pack_start(&paned, true, true, 0);

    let initial_sel = initial_select_id.map(str::to_string).or_else(|| {
        let wb = app.state.borrow();
        sorted_plugins(&wb.plugin_host.list_plugins())
            .first()
            .map(|p| p.manifest.id.clone())
    });
    let dlg_state = Rc::new(RefCell::new(PluginsDialogState {
        filter: PluginFilter::All,
        selected_id: initial_sel,
        banner: None,
    }));
    let syncing = Rc::new(Cell::new(false));
    let refresh_slot: RefreshSlot = Rc::new(RefCell::new(None));

    // Helper: sync external IDE surfaces after any plugin mutation
    let sync_ide_chrome = |app: &Rc<App>| {
        panels::refresh_services(app);
        app.apply_labels();
        app.refresh_editor_chrome();
        app.refresh_status();
    };

    // ------------------------------------------------------------------
    // Rebuild callback (list + counts + banner + details inspector)
    // ------------------------------------------------------------------
    {
        let app = Rc::clone(app);
        let dialog_ref = dialog.clone();
        let dlg_state = Rc::clone(&dlg_state);
        let syncing = Rc::clone(&syncing);
        let search = search.clone();
        let filter_btns = Rc::clone(&filter_btns);
        let summary_lbl = summary_lbl.clone();
        let banner_box = banner_box.clone();
        let banner_lbl = banner_lbl.clone();
        let banner_close = banner_close.clone();
        let list = list.clone();
        let detail_box = detail_box.clone();
        let refresh_holder = Rc::clone(&refresh_slot);

        let rebuild: Rc<dyn Fn()> = Rc::new(move || {
            syncing.set(true);

            let (plugins, l10n, accent_hex, muted_hex, success_hex, warning_hex, error_hex) = {
                let wb = app.state.borrow();
                let owned: Vec<RegisteredPlugin> = sorted_plugins(&wb.plugin_host.list_plugins())
                    .into_iter()
                    .cloned()
                    .collect();
                (
                    owned,
                    wb.l10n.clone(),
                    wb.theme.ui.accent.clone(),
                    wb.theme.ui.text_muted.clone(),
                    wb.theme.ui.success.clone(),
                    wb.theme.ui.warning.clone(),
                    wb.theme.ui.error.clone(),
                )
            };

            let total_count = plugins.len();
            let bundled_count = plugins.iter().filter(|p| p.builtin).count();
            let installed_count = total_count.saturating_sub(bundled_count);
            let enabled_count = plugins
                .iter()
                .filter(|p| p.state == PluginState::Enabled)
                .count();
            let disabled_count = total_count.saturating_sub(enabled_count);

            let (active_filter, current_sel, current_banner) = {
                let st = dlg_state.borrow();
                (st.filter, st.selected_id.clone(), st.banner.clone())
            };

            // Update filter pills & summary
            for &(flt, key, ref btn) in filter_btns.iter() {
                let cnt = match flt {
                    PluginFilter::All => total_count,
                    PluginFilter::Bundled => bundled_count,
                    PluginFilter::Installed => installed_count,
                    PluginFilter::Enabled => enabled_count,
                    PluginFilter::Disabled => disabled_count,
                };
                btn.set_label(&format!("{} ({cnt})", l10n.t(key)));
                set_class(btn, "glc-active", flt == active_filter);
            }
            summary_lbl.set_text(&l10n.t_args(
                "plugins-summary",
                &[
                    ("enabled", &enabled_count.to_string()),
                    ("total", &total_count.to_string()),
                ],
            ));

            // Update feedback banner
            match current_banner {
                Some(b) => {
                    banner_lbl.set_text(&b.message);
                    set_class(&banner_box, "glc-plugin-banner-err", b.is_error);
                    set_class(&banner_box, "glc-plugin-banner-ok", !b.is_error);
                    banner_lbl.show();
                    banner_close.show_all();
                    banner_box.show();
                }
                None => {
                    banner_box.hide();
                }
            }

            // Filter plugins by search + filter pill
            let query = search.text().to_string().trim().to_ascii_lowercase();
            let filtered: Vec<&RegisteredPlugin> = plugins
                .iter()
                .filter(|p| match active_filter {
                    PluginFilter::All => true,
                    PluginFilter::Bundled => p.builtin,
                    PluginFilter::Installed => !p.builtin,
                    PluginFilter::Enabled => p.state == PluginState::Enabled,
                    PluginFilter::Disabled => p.state == PluginState::Disabled,
                })
                .filter(|p| matches_plugin_query(p, &query))
                .collect();

            // Resolve selection (preserve if still visible, else select first visible, or keep existing if still registered)
            let resolved_sel = match current_sel {
                Some(ref id) if filtered.iter().any(|p| p.manifest.id == *id) => Some(id.clone()),
                _ => filtered.first().map(|p| p.manifest.id.clone()),
            };
            dlg_state.borrow_mut().selected_id = resolved_sel.clone();

            // Rebuild left list
            for child in list.children() {
                list.remove(&child);
            }

            let scale = list.scale_factor();
            if filtered.is_empty() {
                let row = gtk::ListBoxRow::new();
                row.set_selectable(false);
                row.set_activatable(false);
                let empty = gtk::Label::new(Some(&l10n.t("plugins-empty")));
                add_class(&empty, "glc-muted");
                empty.set_margin_top(28);
                empty.set_margin_bottom(28);
                empty.set_margin_start(12);
                empty.set_margin_end(12);
                empty.set_line_wrap(true);
                row.add(&empty);
                list.add(&row);
            } else {
                let show_groups = matches!(
                    active_filter,
                    PluginFilter::All | PluginFilter::Enabled | PluginFilter::Disabled
                ) && filtered.iter().any(|p| !p.builtin)
                    && filtered.iter().any(|p| p.builtin);
                let mut last_builtin: Option<bool> = None;
                let mut selected_row_widget: Option<gtk::ListBoxRow> = None;

                for pl in &filtered {
                    if show_groups && last_builtin != Some(pl.builtin) {
                        last_builtin = Some(pl.builtin);
                        let hdr_row = gtk::ListBoxRow::new();
                        hdr_row.set_selectable(false);
                        hdr_row.set_activatable(false);
                        let hdr_key = if pl.builtin {
                            "plugins-filter-bundled"
                        } else {
                            "plugins-filter-installed"
                        };
                        let hdr_lbl = gtk::Label::new(Some(&l10n.t(hdr_key).to_uppercase()));
                        add_class(&hdr_lbl, "glc-section-title");
                        hdr_lbl.set_halign(gtk::Align::Start);
                        hdr_lbl.set_margin_start(10);
                        hdr_lbl.set_margin_top(8);
                        hdr_lbl.set_margin_bottom(2);
                        hdr_row.add(&hdr_lbl);
                        list.add(&hdr_row);
                    }

                    let enabled = pl.state == PluginState::Enabled;
                    let row = gtk::ListBoxRow::new();
                    row.set_widget_name(&pl.manifest.id);
                    if !enabled {
                        add_class(&row, "glc-plugin-disabled");
                    }

                    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    add_class(&hbox, "glc-plugin-row");

                    let icon_color = if enabled { &accent_hex } else { &muted_hex };
                    let ico = icon_image(IconId::Puzzle, icon_color, 18, scale);
                    ico.set_valign(gtk::Align::Center);
                    hbox.pack_start(&ico, false, false, 0);

                    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
                    vbox.set_hexpand(true);

                    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let name_lbl = gtk::Label::new(None);
                    name_lbl.set_markup(&format!(
                        "<b>{}</b>",
                        glib::markup_escape_text(&pl.manifest.name)
                    ));
                    name_lbl.set_halign(gtk::Align::Start);
                    name_lbl.set_ellipsize(pango::EllipsizeMode::End);
                    top.pack_start(&name_lbl, false, true, 0);

                    let ver_lbl = gtk::Label::new(Some(&format!("v{}", pl.manifest.version)));
                    add_class(&ver_lbl, "glc-muted");
                    add_class(&ver_lbl, "glc-small");
                    top.pack_start(&ver_lbl, false, false, 0);

                    let origin_pill = gtk::Label::new(Some(&l10n.t(if pl.builtin {
                        "plugins-bundled"
                    } else {
                        "plugins-user-installed"
                    })));
                    add_class(&origin_pill, "glc-pill");
                    if !pl.builtin {
                        add_class(&origin_pill, "glc-accent");
                    }
                    top.pack_end(&origin_pill, false, false, 0);
                    vbox.pack_start(&top, false, false, 0);

                    let desc_text = if pl.manifest.description.trim().is_empty() {
                        pl.manifest.id.clone()
                    } else {
                        pl.manifest.description.clone()
                    };
                    let desc_lbl = gtk::Label::new(Some(&desc_text));
                    add_class(&desc_lbl, "glc-muted");
                    add_class(&desc_lbl, "glc-small");
                    desc_lbl.set_halign(gtk::Align::Start);
                    desc_lbl.set_ellipsize(pango::EllipsizeMode::End);
                    vbox.pack_start(&desc_lbl, false, false, 0);

                    hbox.pack_start(&vbox, true, true, 0);

                    let chk = gtk::CheckButton::new();
                    chk.set_active(enabled);
                    chk.set_valign(gtk::Align::Center);
                    chk.set_tooltip_text(Some(&l10n.t(if enabled {
                        "plugins-disable"
                    } else {
                        "plugins-enable"
                    })));
                    {
                        let app = Rc::clone(&app);
                        let syncing = Rc::clone(&syncing);
                        let refresh_holder = Rc::clone(&refresh_holder);
                        let plugin_id = pl.manifest.id.clone();
                        chk.connect_toggled(move |c| {
                            if syncing.get() {
                                return;
                            }
                            let want_enabled = c.is_active();
                            let _ = app
                                .state
                                .borrow_mut()
                                .set_plugin_enabled(&plugin_id, want_enabled);
                            sync_ide_chrome(&app);
                            let rh = Rc::clone(&refresh_holder);
                            glib::idle_add_local_once(move || {
                                if let Some(cb) = rh.borrow().as_ref() {
                                    cb();
                                }
                            });
                        });
                    }
                    hbox.pack_end(&chk, false, false, 0);

                    row.add(&hbox);
                    if resolved_sel.as_deref() == Some(pl.manifest.id.as_str()) {
                        selected_row_widget = Some(row.clone());
                    }
                    list.add(&row);
                }

                list.show_all();
                if let Some(ref sel_row) = selected_row_widget {
                    list.select_row(Some(sel_row));
                }
            }
            list.show_all();

            // Rebuild right details inspector
            let selected_plugin = resolved_sel
                .as_deref()
                .and_then(|id| plugins.iter().find(|p| p.manifest.id == id));

            render_plugin_details(
                &detail_box,
                selected_plugin,
                &l10n,
                &DetailPalette {
                    accent: &accent_hex,
                    muted: &muted_hex,
                    success: &success_hex,
                    warning: &warning_hex,
                    error: &error_hex,
                },
                &app,
                &dialog_ref,
                &dlg_state,
                &refresh_holder,
            );

            syncing.set(false);
        });

        *refresh_slot.borrow_mut() = Some(rebuild);
    }

    // ------------------------------------------------------------------
    // Signal wiring
    // ------------------------------------------------------------------
    {
        let dlg_state = Rc::clone(&dlg_state);
        let refresh_slot = Rc::clone(&refresh_slot);
        banner_close.connect_clicked(move |_| {
            dlg_state.borrow_mut().banner = None;
            if let Some(cb) = refresh_slot.borrow().as_ref() {
                cb();
            }
        });
    }

    {
        let refresh_slot = Rc::clone(&refresh_slot);
        search.connect_search_changed(move |_| {
            if let Some(cb) = refresh_slot.borrow().as_ref() {
                cb();
            }
        });
    }

    for &(flt, _, ref btn) in filter_btns.iter() {
        let dlg_state = Rc::clone(&dlg_state);
        let refresh_slot = Rc::clone(&refresh_slot);
        btn.connect_clicked(move |_| {
            dlg_state.borrow_mut().filter = flt;
            if let Some(cb) = refresh_slot.borrow().as_ref() {
                cb();
            }
        });
    }

    {
        let dlg_state = Rc::clone(&dlg_state);
        let syncing = Rc::clone(&syncing);
        let refresh_slot = Rc::clone(&refresh_slot);
        let app = Rc::clone(app);
        let dialog_ref = dialog.clone();
        let detail_box = detail_box.clone();
        list.connect_row_selected(move |_, opt_row| {
            if syncing.get() {
                return;
            }
            let Some(row) = opt_row else {
                return;
            };
            let id = row.widget_name().to_string();
            if id.is_empty() || id.starts_with("Gtk") {
                return;
            }
            dlg_state.borrow_mut().selected_id = Some(id.clone());

            let (plugin_opt, l10n, accent_hex, muted_hex, success_hex, warning_hex, error_hex) = {
                let wb = app.state.borrow();
                (
                    wb.plugin_host.get(&id).cloned(),
                    wb.l10n.clone(),
                    wb.theme.ui.accent.clone(),
                    wb.theme.ui.text_muted.clone(),
                    wb.theme.ui.success.clone(),
                    wb.theme.ui.warning.clone(),
                    wb.theme.ui.error.clone(),
                )
            };
            render_plugin_details(
                &detail_box,
                plugin_opt.as_ref(),
                &l10n,
                &DetailPalette {
                    accent: &accent_hex,
                    muted: &muted_hex,
                    success: &success_hex,
                    warning: &warning_hex,
                    error: &error_hex,
                },
                &app,
                &dialog_ref,
                &dlg_state,
                &refresh_slot,
            );
        });
    }

    // Install Plugin from Disk button -> local file picker
    {
        let app = Rc::clone(app);
        let dialog_ref = dialog.clone();
        let dlg_state = Rc::clone(&dlg_state);
        let refresh_slot = Rc::clone(&refresh_slot);
        let search = search.clone();
        install_btn.connect_clicked(move |_| {
            let l10n = app.state.borrow().l10n.clone();
            let Some(chosen) = pick_plugin_file(&dialog_ref, &l10n) else {
                return;
            };

            let first_attempt = app
                .state
                .borrow_mut()
                .install_plugin_from_file(&chosen, false);

            let final_res = match first_attempt {
                Ok(id) => Ok(id),
                Err(HostError::AlreadyRegistered(existing_id)) => {
                    if confirm_replace_plugin(&dialog_ref, &l10n, &existing_id) {
                        app.state
                            .borrow_mut()
                            .install_plugin_from_file(&chosen, true)
                    } else {
                        return;
                    }
                }
                Err(other) => Err(other),
            };

            // Capabilities are shown and must be approved before the plugin stays installed;
            // declining rolls the installation back.
            let final_res = match final_res {
                Ok(installed_id) => {
                    let prompts: Vec<_> = app
                        .state
                        .borrow()
                        .plugin_host
                        .get(&installed_id)
                        .map(|p| {
                            p.manifest
                                .capabilities
                                .iter()
                                .map(|c| (p.manifest.name.clone(), c.to_prompt()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let approved = prompts.is_empty() || {
                        let name = prompts[0].0.clone();
                        let detail = prompts
                            .iter()
                            .map(|(_, p)| format!("• {} — {}", p.title, p.description))
                            .collect::<Vec<_>>()
                            .join("\n");
                        crate::gui::git_dialogs::confirm_git(
                            &app,
                            &l10n.t_args("plugins-consent-title", &[("name", &name)]),
                            &detail,
                            &l10n.t("plugins-consent-allow"),
                            false,
                        )
                    };
                    if approved {
                        Ok(installed_id)
                    } else {
                        let _ = app.state.borrow_mut().uninstall_plugin(&installed_id);
                        app.state.borrow_mut().status_message = l10n.t("plugins-consent-declined");
                        app.refresh_status();
                        return;
                    }
                }
                other => other,
            };

            match final_res {
                Ok(installed_id) => {
                    let display_name = app
                        .state
                        .borrow()
                        .plugin_host
                        .get(&installed_id)
                        .map(|p| p.manifest.name.clone())
                        .unwrap_or_else(|| installed_id.clone());
                    {
                        let mut st = dlg_state.borrow_mut();
                        st.selected_id = Some(installed_id);
                        if st.filter == PluginFilter::Bundled || st.filter == PluginFilter::Disabled
                        {
                            st.filter = PluginFilter::All;
                        }
                        st.banner = Some(DialogBanner {
                            is_error: false,
                            message: l10n
                                .t_args("plugins-installed-ok", &[("name", &display_name)]),
                        });
                    }
                    search.set_text("");
                    sync_ide_chrome(&app);
                }
                Err(err) => {
                    dlg_state.borrow_mut().banner = Some(DialogBanner {
                        is_error: true,
                        message: l10n
                            .t_args("plugins-install-failed", &[("err", &err.to_string())]),
                    });
                }
            }

            if let Some(cb) = refresh_slot.borrow().as_ref() {
                cb();
            }
        });
    }

    // Initial populate & show
    if let Some(cb) = refresh_slot.borrow().as_ref() {
        cb();
    }
    dialog.show_all();
    // Ensure hidden banner stays hidden after `dialog.show_all()`
    if dlg_state.borrow().banner.is_none() {
        banner_box.hide();
    }

    let _ = dialog.run();
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    // The refresh closure and its slot reference each other: break the cycle.
    refresh_slot.borrow_mut().take();
}

struct DetailPalette<'a> {
    accent: &'a str,
    muted: &'a str,
    success: &'a str,
    warning: &'a str,
    error: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn render_plugin_details(
    container: &gtk::Box,
    plugin: Option<&RegisteredPlugin>,
    l10n: &Localizer,
    pal: &DetailPalette<'_>,
    app: &Rc<App>,
    parent_dialog: &gtk::Dialog,
    dlg_state: &Rc<RefCell<PluginsDialogState>>,
    refresh_slot: &RefreshSlot,
) {
    for child in container.children() {
        container.remove(&child);
    }

    let Some(pl) = plugin else {
        let hint = gtk::Label::new(Some(&l10n.t("plugins-select-hint")));
        add_class(&hint, "glc-muted");
        hint.set_line_wrap(true);
        hint.set_margin_top(40);
        container.pack_start(&hint, false, false, 0);
        container.show_all();
        return;
    };

    let scale = container.scale_factor();
    let enabled = pl.state == PluginState::Enabled;
    let m = &pl.manifest;

    // ------------------------------------------------------------------
    // Header: icon + title/id/badges + Enable/Disable & Uninstall buttons
    // ------------------------------------------------------------------
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let ico_color = if enabled { pal.accent } else { pal.muted };
    let big_ico = icon_image(IconId::Puzzle, ico_color, 30, scale);
    big_ico.set_valign(gtk::Align::Start);
    hdr.pack_start(&big_ico, false, false, 0);

    let title_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    title_col.set_hexpand(true);

    let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title_lbl = gtk::Label::new(Some(&m.name));
    add_class(&title_lbl, "glc-plugin-detail-title");
    title_lbl.set_halign(gtk::Align::Start);
    title_lbl.set_selectable(true);
    name_row.pack_start(&title_lbl, false, false, 0);

    let ver_pill = gtk::Label::new(Some(&format!("v{}", m.version)));
    add_class(&ver_pill, "glc-pill");
    name_row.pack_start(&ver_pill, false, false, 0);

    let state_pill = gtk::Label::new(Some(&l10n.t(if enabled {
        "plugins-enabled"
    } else {
        "plugins-disabled"
    })));
    add_class(&state_pill, "glc-pill");
    if enabled {
        add_class(&state_pill, "glc-success");
    }
    name_row.pack_start(&state_pill, false, false, 0);
    title_col.pack_start(&name_row, false, false, 0);

    let sub_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let id_lbl = gtk::Label::new(Some(&m.id));
    add_class(&id_lbl, "glc-muted");
    add_class(&id_lbl, "glc-mono");
    add_class(&id_lbl, "glc-small");
    id_lbl.set_selectable(true);
    sub_row.pack_start(&id_lbl, false, false, 0);

    let origin_pill = gtk::Label::new(Some(&l10n.t(if pl.builtin {
        "plugins-bundled"
    } else {
        "plugins-user-installed"
    })));
    add_class(&origin_pill, "glc-pill");
    if !pl.builtin {
        add_class(&origin_pill, "glc-accent");
    }
    sub_row.pack_start(&origin_pill, false, false, 0);

    let tier_key = match m.tier {
        PluginTier::Declarative => "plugins-tier-declarative",
        PluginTier::Wasm => "plugins-tier-wasm",
        PluginTier::ExternalProcess => "plugins-tier-external",
    };
    let tier_pill = gtk::Label::new(Some(&l10n.t(tier_key)));
    add_class(&tier_pill, "glc-pill");
    add_class(&tier_pill, "glc-info");
    sub_row.pack_start(&tier_pill, false, false, 0);
    title_col.pack_start(&sub_row, false, false, 0);

    hdr.pack_start(&title_col, true, true, 0);

    // Action buttons
    let actions_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    actions_box.set_valign(gtk::Align::Start);

    let toggle_btn = gtk::Button::with_label(&l10n.t(if enabled {
        "plugins-disable"
    } else {
        "plugins-enable"
    }));
    if enabled {
        add_class(&toggle_btn, "glc-outline");
    } else {
        add_class(&toggle_btn, "glc-accent");
    }
    {
        let app = Rc::clone(app);
        let refresh_slot = Rc::clone(refresh_slot);
        let plugin_id = m.id.clone();
        let next_enabled = !enabled;
        toggle_btn.connect_clicked(move |_| {
            let _ = app
                .state
                .borrow_mut()
                .set_plugin_enabled(&plugin_id, next_enabled);
            panels::refresh_services(&app);
            app.apply_labels();
            app.refresh_editor_chrome();
            app.refresh_status();
            let rh = Rc::clone(&refresh_slot);
            glib::idle_add_local_once(move || {
                if let Some(cb) = rh.borrow().as_ref() {
                    cb();
                }
            });
        });
    }
    actions_box.pack_start(&toggle_btn, false, false, 0);

    if !pl.builtin {
        let uninstall_btn = gtk::Button::new();
        add_class(&uninstall_btn, "glc-danger");
        let u_inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        u_inner.pack_start(
            &icon_image(IconId::Trash, pal.error, 13, scale),
            false,
            false,
            0,
        );
        u_inner.pack_start(
            &gtk::Label::new(Some(&l10n.t("plugins-uninstall"))),
            false,
            false,
            0,
        );
        uninstall_btn.add(&u_inner);
        {
            let app = Rc::clone(app);
            let parent_dialog = parent_dialog.clone();
            let dlg_state = Rc::clone(dlg_state);
            let refresh_slot = Rc::clone(refresh_slot);
            let plugin_id = m.id.clone();
            let plugin_name = m.name.clone();
            uninstall_btn.connect_clicked(move |_| {
                let l10n = app.state.borrow().l10n.clone();
                if !confirm_uninstall_plugin(&parent_dialog, &l10n, &plugin_name) {
                    return;
                }
                let res = app.state.borrow_mut().uninstall_plugin(&plugin_id);
                match res {
                    Ok(()) => {
                        let mut st = dlg_state.borrow_mut();
                        st.selected_id = None;
                        st.banner = Some(DialogBanner {
                            is_error: false,
                            message: l10n
                                .t_args("plugins-uninstalled-ok", &[("name", &plugin_name)]),
                        });
                        panels::refresh_services(&app);
                        app.apply_labels();
                        app.refresh_status();
                    }
                    Err(e) => {
                        dlg_state.borrow_mut().banner = Some(DialogBanner {
                            is_error: true,
                            message: e.to_string(),
                        });
                    }
                }
                let rh = Rc::clone(&refresh_slot);
                glib::idle_add_local_once(move || {
                    if let Some(cb) = rh.borrow().as_ref() {
                        cb();
                    }
                });
            });
        }
        actions_box.pack_start(&uninstall_btn, false, false, 0);
    }

    hdr.pack_end(&actions_box, false, false, 0);
    container.pack_start(&hdr, false, false, 0);

    if pl.builtin {
        let note = gtk::Label::new(Some(&l10n.t("plugins-builtin-note")));
        add_class(&note, "glc-muted");
        add_class(&note, "glc-small");
        note.set_halign(gtk::Align::Start);
        note.set_line_wrap(true);
        container.pack_start(&note, false, false, 0);
    }

    container.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        2,
    );

    // Description
    if !m.description.trim().is_empty() {
        let desc = gtk::Label::new(Some(&m.description));
        desc.set_halign(gtk::Align::Start);
        desc.set_xalign(0.0);
        desc.set_line_wrap(true);
        desc.set_selectable(true);
        container.pack_start(&desc, false, false, 0);
    }

    // Metadata strip (Author · License · API Version)
    let meta_box = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    add_class(&meta_box, "glc-plugin-card");
    if !m.author.trim().is_empty() {
        meta_box.pack_start(
            &meta_kv(&l10n.t("plugins-author"), &m.author),
            false,
            false,
            0,
        );
    }
    if !m.license.trim().is_empty() {
        meta_box.pack_start(
            &meta_kv(&l10n.t("plugins-license"), &m.license),
            false,
            false,
            0,
        );
    }
    meta_box.pack_start(
        &meta_kv(&l10n.t("plugins-api-version"), &m.api_version.to_string()),
        false,
        false,
        0,
    );
    container.pack_start(&meta_box, false, false, 0);

    // ------------------------------------------------------------------
    // Contributions section
    // ------------------------------------------------------------------
    container.pack_start(
        &detail_section_header(&l10n.t("plugins-section-contributions")),
        false,
        false,
        0,
    );
    let contrib_items = collect_contribution_rows(pl);
    if contrib_items.is_empty() {
        let none = gtk::Label::new(Some(&l10n.t("plugins-no-contributions")));
        add_class(&none, "glc-muted");
        add_class(&none, "glc-small");
        none.set_halign(gtk::Align::Start);
        container.pack_start(&none, false, false, 0);
    } else {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 5);
        add_class(&card, "glc-plugin-card");
        for (kind_tag, title, detail) in contrib_items {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let tag = gtk::Label::new(Some(&kind_tag));
            add_class(&tag, "glc-pill");
            add_class(&tag, "glc-accent");
            row.pack_start(&tag, false, false, 0);

            let t_lbl = gtk::Label::new(Some(&title));
            t_lbl.set_halign(gtk::Align::Start);
            t_lbl.set_ellipsize(pango::EllipsizeMode::End);
            row.pack_start(&t_lbl, false, true, 0);

            if !detail.is_empty() {
                let d_lbl = gtk::Label::new(Some(&detail));
                add_class(&d_lbl, "glc-muted");
                add_class(&d_lbl, "glc-mono");
                add_class(&d_lbl, "glc-small");
                d_lbl.set_halign(gtk::Align::End);
                d_lbl.set_ellipsize(pango::EllipsizeMode::End);
                row.pack_end(&d_lbl, false, true, 0);
            }
            card.pack_start(&row, false, false, 0);
        }
        container.pack_start(&card, false, false, 0);
    }

    // ------------------------------------------------------------------
    // WASM module info (Tier 2 WASM plugins)
    // ------------------------------------------------------------------
    if let Some(ref wasm) = pl.wasm_info {
        container.pack_start(
            &detail_section_header(&l10n.t("plugins-section-wasm")),
            false,
            false,
            0,
        );
        let wcard = gtk::Box::new(gtk::Orientation::Vertical, 4);
        add_class(&wcard, "glc-plugin-card");
        let exports: Vec<String> = wasm.exports.iter().map(|e| e.name.clone()).collect();
        let imports: Vec<String> = wasm
            .imports
            .iter()
            .map(|i| format!("{}::{}", i.module, i.name))
            .collect();
        let info_lines = [
            format!(
                "Size: {} bytes ({}) · SHA-256: {}…",
                wasm.byte_len,
                if wasm.is_component {
                    "Component"
                } else {
                    "Core Module"
                },
                wasm.sha256.chars().take(16).collect::<String>()
            ),
            format!(
                "Exports ({}): {}",
                exports.len(),
                if exports.is_empty() {
                    "—".into()
                } else {
                    exports.join(", ")
                }
            ),
            format!(
                "Host imports ({}): {}",
                imports.len(),
                if imports.is_empty() {
                    "—".into()
                } else {
                    imports.join(", ")
                }
            ),
        ];
        for line in info_lines {
            let l = gtk::Label::new(Some(&line));
            add_class(&l, "glc-mono");
            add_class(&l, "glc-small");
            l.set_halign(gtk::Align::Start);
            l.set_line_wrap(true);
            l.set_selectable(true);
            wcard.pack_start(&l, false, false, 0);
        }
        container.pack_start(&wcard, false, false, 0);
    }

    // ------------------------------------------------------------------
    // Permissions & Capabilities section
    // ------------------------------------------------------------------
    container.pack_start(
        &detail_section_header(&l10n.t("plugins-section-permissions")),
        false,
        false,
        0,
    );
    if m.capabilities.is_empty() {
        let safe_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&safe_row, "glc-plugin-card");
        safe_row.pack_start(
            &icon_image(IconId::Shield, pal.success, 14, scale),
            false,
            false,
            0,
        );
        let l = gtk::Label::new(Some(&l10n.t("plugins-no-permissions")));
        add_class(&l, "glc-small");
        l.set_halign(gtk::Align::Start);
        l.set_line_wrap(true);
        safe_row.pack_start(&l, true, true, 0);
        container.pack_start(&safe_row, false, false, 0);
    } else {
        let pcard = gtk::Box::new(gtk::Orientation::Vertical, 6);
        add_class(&pcard, "glc-plugin-card");
        for cap in &m.capabilities {
            let prompt = cap.to_prompt();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let (risk_key, risk_cls, shield_color) = match prompt.risk_level {
                RiskLevel::Low => ("plugins-risk-low", "glc-success", pal.success),
                RiskLevel::Medium => ("plugins-risk-medium", "glc-warning", pal.warning),
                RiskLevel::High => ("plugins-risk-high", "glc-error", pal.error),
            };
            row.pack_start(
                &icon_image(IconId::Shield, shield_color, 14, scale),
                false,
                false,
                0,
            );
            let text_col = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let top_line = gtk::Label::new(None);
            top_line.set_markup(&format!(
                "<b>{}</b>  <span size='smaller'>({})</span>",
                glib::markup_escape_text(&prompt.title),
                glib::markup_escape_text(&prompt.capability)
            ));
            top_line.set_halign(gtk::Align::Start);
            text_col.pack_start(&top_line, false, false, 0);

            let desc_line = gtk::Label::new(Some(&prompt.description));
            add_class(&desc_line, "glc-muted");
            add_class(&desc_line, "glc-small");
            desc_line.set_halign(gtk::Align::Start);
            desc_line.set_xalign(0.0);
            desc_line.set_line_wrap(true);
            text_col.pack_start(&desc_line, false, false, 0);
            row.pack_start(&text_col, true, true, 0);

            let risk_pill = gtk::Label::new(Some(&l10n.t(risk_key)));
            add_class(&risk_pill, "glc-pill");
            add_class(&risk_pill, risk_cls);
            risk_pill.set_valign(gtk::Align::Start);
            row.pack_end(&risk_pill, false, false, 0);

            pcard.pack_start(&row, false, false, 0);
        }
        container.pack_start(&pcard, false, false, 0);
    }

    // ------------------------------------------------------------------
    // Location section
    // ------------------------------------------------------------------
    container.pack_start(
        &detail_section_header(&l10n.t("plugins-section-location")),
        false,
        false,
        0,
    );
    let loc_text = if pl.builtin {
        l10n.t("plugins-location-bundled")
    } else if let Some(ref dir) = pl.root_dir {
        dir.display().to_string()
    } else {
        m.entry.clone().unwrap_or_else(|| "—".into())
    };
    let loc_lbl = gtk::Label::new(Some(&loc_text));
    add_class(&loc_lbl, "glc-muted");
    add_class(&loc_lbl, "glc-mono");
    add_class(&loc_lbl, "glc-small");
    loc_lbl.set_halign(gtk::Align::Start);
    loc_lbl.set_xalign(0.0);
    loc_lbl.set_line_wrap(true);
    loc_lbl.set_selectable(true);
    container.pack_start(&loc_lbl, false, false, 0);

    container.show_all();
}

fn detail_section_header(title: &str) -> gtk::Label {
    let lbl = gtk::Label::new(Some(&title.to_uppercase()));
    add_class(&lbl, "glc-section-title");
    lbl.set_halign(gtk::Align::Start);
    lbl.set_margin_top(4);
    lbl
}

fn meta_kv(key: &str, value: &str) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let k = gtk::Label::new(Some(&key.to_uppercase()));
    add_class(&k, "glc-muted");
    add_class(&k, "glc-small");
    k.set_halign(gtk::Align::Start);
    let v = gtk::Label::new(Some(value));
    v.set_halign(gtk::Align::Start);
    v.set_selectable(true);
    b.pack_start(&k, false, false, 0);
    b.pack_start(&v, false, false, 0);
    b
}

fn collect_contribution_rows(pl: &RegisteredPlugin) -> Vec<(String, String, String)> {
    let c = &pl.manifest.contributions;
    let mut rows = Vec::new();
    for g in &c.grammars {
        let exts = if g.extensions.is_empty() {
            g.scope_name.clone()
        } else {
            g.extensions.join(" ")
        };
        rows.push(("Language".into(), g.language.clone(), exts));
    }
    for lsp in &c.lsp_servers {
        rows.push((
            "LSP".into(),
            format!("{} ({})", lsp.id, lsp.languages.join(", ")),
            lsp.command.clone(),
        ));
    }
    for dap in &c.dap_adapters {
        let transport = match dap.transport {
            DapTransport::Stdio => "stdio".to_string(),
            DapTransport::Tcp { default_port } => format!("tcp:{default_port}"),
        };
        rows.push((
            "DAP".into(),
            format!("{} ({})", dap.id, dap.languages.join(", ")),
            format!("{} · {transport}", dap.command),
        ));
    }
    for fw in &c.frameworks {
        rows.push((
            "Framework".into(),
            format!("{} ({})", fw.name, fw.language),
            fw.features.join(", "),
        ));
    }
    for cmd in &c.commands {
        rows.push((
            "Command".into(),
            format!("{}: {}", cmd.category, cmd.title),
            cmd.shortcut.clone().unwrap_or_else(|| cmd.id.clone()),
        ));
    }
    for panel in &c.panels {
        let loc = match panel.location {
            PanelLocation::Left => "left",
            PanelLocation::Right => "right",
            PanelLocation::Bottom => "bottom",
        };
        rows.push(("Panel".into(), panel.title.clone(), loc.into()));
    }
    for th in &c.themes {
        rows.push(("Theme".into(), th.name.clone(), format!("{:?}", th.variant)));
    }
    for sn in &c.snippets {
        rows.push(("Snippets".into(), sn.language.clone(), sn.path.clone()));
    }
    for km in &c.keymaps {
        rows.push(("Keymap".into(), km.name.clone(), km.id.clone()));
    }
    for sc in &c.json_schemas {
        rows.push((
            "Schema".into(),
            sc.file_match.join(", "),
            sc.schema_path.clone(),
        ));
    }
    for tpl in &c.project_templates {
        rows.push((
            "Template".into(),
            format!("{} ({})", tpl.name, tpl.language),
            tpl.id.clone(),
        ));
    }
    rows
}

/// Orders user-installed plugins first, then built-in plugins, alphabetically by display name.
fn sorted_plugins<'a>(plugins: &[&'a RegisteredPlugin]) -> Vec<&'a RegisteredPlugin> {
    let mut out = plugins.to_vec();
    out.sort_by(|a, b| {
        a.builtin
            .cmp(&b.builtin)
            .then_with(|| {
                a.manifest
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.manifest.name.to_ascii_lowercase())
            })
            .then_with(|| a.manifest.id.cmp(&b.manifest.id))
    });
    out
}

fn matches_plugin_query(pl: &RegisteredPlugin, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let m = &pl.manifest;
    if m.name.to_ascii_lowercase().contains(query_lower)
        || m.id.to_ascii_lowercase().contains(query_lower)
        || m.description.to_ascii_lowercase().contains(query_lower)
        || m.author.to_ascii_lowercase().contains(query_lower)
    {
        return true;
    }
    let c = &m.contributions;
    c.grammars
        .iter()
        .any(|g| g.language.to_ascii_lowercase().contains(query_lower))
        || c.lsp_servers.iter().any(|l| {
            l.id.to_ascii_lowercase().contains(query_lower)
                || l.command.to_ascii_lowercase().contains(query_lower)
        })
        || c.frameworks
            .iter()
            .any(|f| f.name.to_ascii_lowercase().contains(query_lower))
        || c.commands.iter().any(|cmd| {
            cmd.title.to_ascii_lowercase().contains(query_lower)
                || cmd.id.to_ascii_lowercase().contains(query_lower)
        })
}

fn pick_plugin_file(parent: &gtk::Dialog, l10n: &Localizer) -> Option<PathBuf> {
    let chooser = gtk::FileChooserDialog::with_buttons(
        Some(&l10n.t("plugins-choose-file")),
        Some(parent),
        gtk::FileChooserAction::Open,
        &[
            (&l10n.t("ui-cancel"), gtk::ResponseType::Cancel),
            (&l10n.t("ui-open"), gtk::ResponseType::Accept),
        ],
    );

    let plugin_filter = gtk::FileFilter::new();
    plugin_filter.set_name(Some(&l10n.t("plugins-file-filter")));
    for pat in &[
        "*.glcode-plugin",
        "*.zip",
        "*.tar.gz",
        "*.tgz",
        "*.toml",
        "*.wasm",
    ] {
        plugin_filter.add_pattern(pat);
    }
    chooser.add_filter(plugin_filter);

    let all_filter = gtk::FileFilter::new();
    all_filter.set_name(Some(&l10n.t("plugins-all-files")));
    all_filter.add_pattern("*");
    chooser.add_filter(all_filter);

    if let Some(dir) = dirs::download_dir().or_else(dirs::home_dir) {
        let _ = chooser.set_current_folder(dir);
    }

    let res = if chooser.run() == gtk::ResponseType::Accept {
        chooser.filename()
    } else {
        None
    };
    chooser.hide();
    unsafe {
        chooser.destroy();
    }
    parent.present();
    res
}

fn confirm_replace_plugin(parent: &gtk::Dialog, l10n: &Localizer, plugin_id: &str) -> bool {
    let dlg = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        &l10n.t("plugins-overwrite-title"),
    );
    dlg.set_secondary_text(Some(
        &l10n.t_args("plugins-overwrite-prompt", &[("id", plugin_id)]),
    ));
    dlg.add_button(&l10n.t("ui-cancel"), gtk::ResponseType::Cancel);
    let replace_btn = dlg.add_button(&l10n.t("plugins-replace"), gtk::ResponseType::Yes);
    add_class(&replace_btn, "glc-accent");
    let ok = dlg.run() == gtk::ResponseType::Yes;
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    parent.present();
    ok
}

fn confirm_uninstall_plugin(parent: &gtk::Dialog, l10n: &Localizer, name: &str) -> bool {
    let dlg = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        &l10n.t_args("plugins-uninstall-confirm", &[("name", name)]),
    );
    dlg.set_secondary_text(Some(&l10n.t("plugins-uninstall-note")));
    dlg.add_button(&l10n.t("ui-cancel"), gtk::ResponseType::Cancel);
    let del_btn = dlg.add_button(&l10n.t("plugins-uninstall"), gtk::ResponseType::Yes);
    add_class(&del_btn, "glc-danger");
    let ok = dlg.run() == gtk::ResponseType::Yes;
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    parent.present();
    ok
}
