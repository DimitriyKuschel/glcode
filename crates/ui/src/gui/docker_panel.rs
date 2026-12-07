//! Docker Desktop–level GUI tool window:
//!
//! - Runtime selector (Docker Engine, Docker Desktop, Podman, Colima, OrbStack) + live daemon badge.
//! - Sub-tabs: Containers, Compose, Images, Volumes, Networks.
//! - Containers master-detail with inline Start/Stop/Restart/Shell/Remove controls and a 5-tab
//!   inspector: live streaming Logs (`docker logs -f`), Exec / Interactive PTY Shell, Container
//!   Files browser + preview, formatted Inspect JSON, and live CPU/Mem/Net/Block/PIDs Stats.
//! - Compose stack controls (Up -d, Build & Up, Restart, Down, Logs, Shell, jump to compose.yaml).
//! - Images (Pull, Run new container dialog, Inspect, Remove), Volumes, and Networks management.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use glcode_docker::{
    format_bytes_human, ContainerFileEntry, ContainerInfo, ContainerRuntime, ContainerStats,
    DockerClient, EngineVersionInfo, ImageInfo, NetworkInfo, VolumeInfo,
};
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::{add_class, set_class};
use super::terminal::TerminalView;
use super::App;
use crate::icons::IconId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockerMainTab {
    Containers,
    Compose,
    Images,
    Volumes,
    Networks,
}

impl DockerMainTab {
    fn id(self) -> &'static str {
        match self {
            Self::Containers => "containers",
            Self::Compose => "compose",
            Self::Images => "images",
            Self::Volumes => "volumes",
            Self::Networks => "networks",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    Logs,
    Exec,
    Files,
    Inspect,
    Stats,
}

impl InspectorTab {
    fn id(self) -> &'static str {
        match self {
            Self::Logs => "logs",
            Self::Exec => "exec",
            Self::Files => "files",
            Self::Inspect => "inspect",
            Self::Stats => "stats",
        }
    }
}

struct SnapshotData {
    version: Result<EngineVersionInfo, String>,
    containers: Vec<ContainerInfo>,
    images: Vec<ImageInfo>,
    volumes: Vec<VolumeInfo>,
    networks: Vec<NetworkInfo>,
    compose_ps: Vec<ContainerInfo>,
    error: Option<String>,
}

struct LogStreamHandle {
    stop: Arc<AtomicBool>,
}

impl LogStreamHandle {
    fn cancel(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

pub(crate) struct DockerPanel {
    pub root: gtk::Box,

    // Toolbar
    runtime_combo: gtk::ComboBoxText,
    status_pill: gtk::Label,
    search_entry: gtk::SearchEntry,
    all_check: gtk::CheckButton,
    auto_refresh_check: gtk::CheckButton,
    refresh_btn: gtk::Button,

    // Main sub-tabs
    tab_containers_btn: gtk::Button,
    tab_compose_btn: gtk::Button,
    tab_images_btn: gtk::Button,
    tab_volumes_btn: gtk::Button,
    tab_networks_btn: gtk::Button,
    main_stack: gtk::Stack,
    active_main_tab: Cell<DockerMainTab>,

    // Containers master-detail
    containers_list: gtk::ListBox,
    containers_empty: gtk::Label,
    detail_stack: gtk::Stack,
    detail_placeholder: gtk::Label,
    detail_title: gtk::Label,
    detail_subtitle: gtk::Label,
    detail_state_pill: gtk::Label,
    detail_start_btn: gtk::Button,
    detail_stop_btn: gtk::Button,
    detail_restart_btn: gtk::Button,
    detail_shell_btn: gtk::Button,

    // Inspector sub-tabs
    insp_logs_btn: gtk::Button,
    insp_exec_btn: gtk::Button,
    insp_files_btn: gtk::Button,
    insp_inspect_btn: gtk::Button,
    insp_stats_btn: gtk::Button,
    insp_stack: gtk::Stack,
    active_insp_tab: Cell<InspectorTab>,

    // Logs sub-tab
    logs_follow_check: gtk::CheckButton,
    logs_ts_check: gtk::CheckButton,
    logs_tail_combo: gtk::ComboBoxText,
    logs_filter_entry: gtk::SearchEntry,
    logs_clear_btn: gtk::Button,
    logs_term_btn: gtk::Button,
    logs_view: gtk::TextView,
    logs_scroll: gtk::ScrolledWindow,
    raw_logs_lines: RefCell<Vec<String>>,
    log_stream: RefCell<Option<LogStreamHandle>>,

    // Exec sub-tab
    exec_bash_btn: gtk::Button,
    exec_sh_btn: gtk::Button,
    exec_user_entry: gtk::Entry,
    exec_cmd_entry: gtk::Entry,
    exec_run_btn: gtk::Button,
    exec_clear_btn: gtk::Button,
    exec_output_view: gtk::TextView,
    exec_hint_lbl: gtk::Label,

    // Files sub-tab
    files_path_entry: gtk::Entry,
    files_up_btn: gtk::Button,
    files_open_btn: gtk::Button,
    files_list: gtk::ListBox,
    files_empty: gtk::Label,
    files_preview_hdr: gtk::Label,
    files_preview_view: gtk::TextView,

    // Inspect sub-tab
    inspect_filter_entry: gtk::SearchEntry,
    inspect_refresh_btn: gtk::Button,
    inspect_view: gtk::TextView,
    inspect_raw_json: RefCell<String>,

    // Stats sub-tab
    stats_refresh_btn: gtk::Button,
    stats_cpu_val: gtk::Label,
    stats_mem_val: gtk::Label,
    stats_net_val: gtk::Label,
    stats_block_val: gtk::Label,
    stats_pids_val: gtk::Label,
    stats_all_view: gtk::TextView,

    // Compose tab
    compose_header_lbl: gtk::Label,
    compose_up_btn: gtk::Button,
    compose_build_up_btn: gtk::Button,
    compose_restart_btn: gtk::Button,
    compose_down_btn: gtk::Button,
    compose_logs_btn: gtk::Button,
    compose_list: gtk::ListBox,
    compose_empty: gtk::Label,
    compose_output_view: gtk::TextView,

    // Images / Volumes / Networks tabs
    images_pull_btn: gtk::Button,
    images_list: gtk::ListBox,
    volumes_list: gtk::ListBox,
    networks_list: gtk::ListBox,
    resource_inspect_view: gtk::TextView,
    resource_inspect_hdr: gtk::Label,

    // Cached state
    runtime: RefCell<ContainerRuntime>,
    containers: RefCell<Vec<ContainerInfo>>,
    images: RefCell<Vec<ImageInfo>>,
    volumes: RefCell<Vec<VolumeInfo>>,
    networks: RefCell<Vec<NetworkInfo>>,
    compose_ps: RefCell<Vec<ContainerInfo>>,
    selected_container_id: RefCell<Option<String>>,
    files_entries: RefCell<Vec<ContainerFileEntry>>,
    refresh_in_flight: Cell<bool>,
    initialized: Cell<bool>,
}

fn disable_combo_scroll(combo: &gtk::ComboBoxText) {
    combo.connect_scroll_event(|c, _| {
        c.stop_signal_emission_by_name("scroll-event");
        glib::Propagation::Proceed
    });
}

fn scrolled(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    sw.add(child);
    sw
}

fn mono_view() -> gtk::TextView {
    let tv = gtk::TextView::new();
    tv.set_editable(false);
    tv.set_cursor_visible(false);
    tv.set_monospace(true);
    tv.set_wrap_mode(gtk::WrapMode::WordChar);
    tv.set_left_margin(8);
    tv.set_right_margin(8);
    tv.set_top_margin(6);
    tv.set_bottom_margin(6);
    add_class(&tv, "glc-log");
    tv
}

fn clear_list(list: &gtk::ListBox) {
    for child in list.children() {
        list.remove(&child);
    }
}

fn empty_lbl(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_line_wrap(true);
    l.set_justify(gtk::Justification::Center);
    l.set_margin_top(24);
    l.set_margin_start(16);
    l.set_margin_end(16);
    add_class(&l, "glc-empty");
    l.show();
    l
}

fn make_stat_card(title: &str) -> (gtk::Box, gtk::Label) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
    add_class(&card, "glc-card");
    card.set_margin_top(4);
    card.set_margin_bottom(4);
    card.set_margin_start(4);
    card.set_margin_end(4);
    let t = gtk::Label::new(Some(title));
    t.set_halign(gtk::Align::Start);
    add_class(&t, "glc-dim");
    let v = gtk::Label::new(Some("—"));
    v.set_halign(gtk::Align::Start);
    add_class(&v, "glc-stat-value");
    card.pack_start(&t, false, false, 0);
    card.pack_start(&v, false, false, 0);
    (card, v)
}

fn confirm_remove_dialog(parent: &gtk::Window, message: &str, remove_lbl: &str) -> bool {
    let dlg = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        message,
    );
    dlg.add_button("Cancel", gtk::ResponseType::Cancel);
    dlg.add_button(remove_lbl, gtk::ResponseType::Accept);
    let resp = dlg.run();
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    parent.present();
    resp == gtk::ResponseType::Accept
}

impl DockerPanel {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&root, "glc-docker-panel");

        // ---- Top toolbar ----
        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&toolbar, "glc-subbar");

        let runtime_combo = gtk::ComboBoxText::new();
        runtime_combo.append(Some("engine"), "Docker Engine");
        runtime_combo.append(Some("desktop"), "Docker Desktop");
        runtime_combo.append(Some("podman"), "Podman");
        runtime_combo.append(Some("colima"), "Colima");
        runtime_combo.append(Some("orbstack"), "OrbStack");
        let detected = ContainerRuntime::detect_available();
        let initial_rt = detected
            .into_iter()
            .next()
            .unwrap_or(ContainerRuntime::DockerEngine);
        let initial_id = match initial_rt {
            ContainerRuntime::DockerDesktop => "desktop",
            ContainerRuntime::Podman => "podman",
            ContainerRuntime::Colima => "colima",
            ContainerRuntime::OrbStack => "orbstack",
            _ => "engine",
        };
        runtime_combo.set_active_id(Some(initial_id));
        disable_combo_scroll(&runtime_combo);

        let status_pill = gtk::Label::new(Some("Docker"));
        add_class(&status_pill, "glc-pill");

        let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let make_seg = |txt: &str, active: bool| -> gtk::Button {
            let b = gtk::Button::with_label(txt);
            b.set_relief(gtk::ReliefStyle::None);
            b.set_can_focus(false);
            add_class(&b, "glc-tab-seg");
            if active {
                add_class(&b, "glc-active");
            }
            b
        };
        let tab_containers_btn = make_seg("Containers", true);
        let tab_compose_btn = make_seg("Compose", false);
        let tab_images_btn = make_seg("Images", false);
        let tab_volumes_btn = make_seg("Volumes", false);
        let tab_networks_btn = make_seg("Networks", false);
        for b in [
            &tab_containers_btn,
            &tab_compose_btn,
            &tab_images_btn,
            &tab_volumes_btn,
            &tab_networks_btn,
        ] {
            tab_strip.pack_start(b, false, false, 0);
        }

        let search_entry = gtk::SearchEntry::new();
        search_entry.set_width_chars(20);
        search_entry.set_placeholder_text(Some("Filter…"));

        let all_check = gtk::CheckButton::with_label("All");
        all_check.set_active(true);
        all_check.set_can_focus(false);

        let auto_refresh_check = gtk::CheckButton::with_label("Auto");
        auto_refresh_check.set_active(false);
        auto_refresh_check.set_can_focus(false);

        let refresh_btn = gtk::Button::with_label("Refresh");
        add_class(&refresh_btn, "glc-btn-sm");
        refresh_btn.set_can_focus(false);

        toolbar.pack_start(&runtime_combo, false, false, 0);
        toolbar.pack_start(&status_pill, false, false, 2);
        toolbar.pack_start(&tab_strip, false, false, 6);
        toolbar.pack_end(&refresh_btn, false, false, 0);
        toolbar.pack_end(&auto_refresh_check, false, false, 2);
        toolbar.pack_end(&all_check, false, false, 2);
        toolbar.pack_end(&search_entry, false, false, 4);

        // ---- Main Stack ----
        let main_stack = gtk::Stack::new();
        main_stack.set_transition_type(gtk::StackTransitionType::None);

        // === Page 1: Containers (master-detail) ===
        let containers_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        containers_paned.set_position(370);

        let containers_list = gtk::ListBox::new();
        containers_list.set_selection_mode(gtk::SelectionMode::Single);
        let containers_empty = empty_lbl("Click Refresh to query containers from Docker.");
        containers_list.set_placeholder(Some(&containers_empty));
        let containers_sw = scrolled(&containers_list);
        containers_sw.set_size_request(260, -1);

        // Right detail area
        let detail_stack = gtk::Stack::new();
        let detail_placeholder = empty_lbl(
            "Select a container on the left to inspect logs, run commands, browse files, or view stats.",
        );
        detail_stack.add_named(&detail_placeholder, "empty");

        let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let detail_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&detail_hdr, "glc-subbar");
        let detail_title = gtk::Label::new(None);
        detail_title.set_halign(gtk::Align::Start);
        detail_title.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&detail_title, "glc-bold");
        let detail_subtitle = gtk::Label::new(None);
        detail_subtitle.set_halign(gtk::Align::Start);
        detail_subtitle.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&detail_subtitle, "glc-dim");
        let detail_state_pill = gtk::Label::new(None);
        add_class(&detail_state_pill, "glc-pill");

        let detail_start_btn = gtk::Button::with_label("Start");
        let detail_stop_btn = gtk::Button::with_label("Stop");
        let detail_restart_btn = gtk::Button::with_label("Restart");
        let detail_shell_btn = gtk::Button::with_label("Shell");
        for b in [
            &detail_start_btn,
            &detail_stop_btn,
            &detail_restart_btn,
            &detail_shell_btn,
        ] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
        }
        add_class(&detail_shell_btn, "glc-primary");

        detail_hdr.pack_start(&detail_title, false, false, 2);
        detail_hdr.pack_start(&detail_state_pill, false, false, 2);
        detail_hdr.pack_start(&detail_subtitle, true, true, 4);
        detail_hdr.pack_end(&detail_shell_btn, false, false, 0);
        detail_hdr.pack_end(&detail_restart_btn, false, false, 0);
        detail_hdr.pack_end(&detail_stop_btn, false, false, 0);
        detail_hdr.pack_end(&detail_start_btn, false, false, 0);

        // Inspector sub-tab bar
        let insp_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        add_class(&insp_bar, "glc-subbar");
        let insp_logs_btn = make_seg("Logs", true);
        let insp_exec_btn = make_seg("Exec / Shell", false);
        let insp_files_btn = make_seg("Files", false);
        let insp_inspect_btn = make_seg("Inspect", false);
        let insp_stats_btn = make_seg("Stats", false);
        for b in [
            &insp_logs_btn,
            &insp_exec_btn,
            &insp_files_btn,
            &insp_inspect_btn,
            &insp_stats_btn,
        ] {
            insp_bar.pack_start(b, false, false, 0);
        }

        let insp_stack = gtk::Stack::new();
        insp_stack.set_transition_type(gtk::StackTransitionType::None);

        // Inspector 1: Logs
        let logs_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let logs_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&logs_bar, "glc-subbar");
        let logs_follow_check = gtk::CheckButton::with_label("Follow");
        logs_follow_check.set_active(true);
        logs_follow_check.set_can_focus(false);
        let logs_ts_check = gtk::CheckButton::with_label("Timestamps");
        logs_ts_check.set_can_focus(false);
        let logs_tail_combo = gtk::ComboBoxText::new();
        logs_tail_combo.append(Some("100"), "Tail 100");
        logs_tail_combo.append(Some("500"), "Tail 500");
        logs_tail_combo.append(Some("2000"), "Tail 2000");
        logs_tail_combo.append(Some("all"), "All");
        logs_tail_combo.set_active_id(Some("200"));
        if logs_tail_combo.active_id().is_none() {
            logs_tail_combo.set_active_id(Some("500"));
        }
        disable_combo_scroll(&logs_tail_combo);
        let logs_filter_entry = gtk::SearchEntry::new();
        logs_filter_entry.set_width_chars(18);
        logs_filter_entry.set_placeholder_text(Some("Filter logs…"));
        let logs_clear_btn = gtk::Button::with_label("Clear");
        add_class(&logs_clear_btn, "glc-btn-sm");
        logs_clear_btn.set_can_focus(false);
        let logs_term_btn = gtk::Button::with_label("Open in Terminal");
        add_class(&logs_term_btn, "glc-btn-sm");
        logs_term_btn.set_can_focus(false);
        logs_bar.pack_start(&logs_follow_check, false, false, 0);
        logs_bar.pack_start(&logs_ts_check, false, false, 0);
        logs_bar.pack_start(&logs_tail_combo, false, false, 0);
        logs_bar.pack_start(&logs_filter_entry, true, true, 4);
        logs_bar.pack_end(&logs_term_btn, false, false, 0);
        logs_bar.pack_end(&logs_clear_btn, false, false, 0);

        let logs_view = mono_view();
        let logs_scroll = scrolled(&logs_view);
        logs_page.pack_start(&logs_bar, false, false, 0);
        logs_page.pack_start(&logs_scroll, true, true, 0);
        insp_stack.add_named(&logs_page, InspectorTab::Logs.id());

        // Inspector 2: Exec / Shell
        let exec_page = gtk::Box::new(gtk::Orientation::Vertical, 4);
        exec_page.set_margin_top(6);
        exec_page.set_margin_start(8);
        exec_page.set_margin_end(8);
        exec_page.set_margin_bottom(6);

        let exec_hint_lbl = gtk::Label::new(Some(
            "Launch a live interactive PTY shell in Terminal, or execute a one-shot command below.",
        ));
        exec_hint_lbl.set_halign(gtk::Align::Start);
        add_class(&exec_hint_lbl, "glc-dim");

        let exec_pty_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let exec_bash_btn = gtk::Button::with_label("Open Interactive Bash");
        add_class(&exec_bash_btn, "glc-primary");
        exec_bash_btn.set_can_focus(false);
        let exec_sh_btn = gtk::Button::with_label("Open Interactive /bin/sh");
        add_class(&exec_sh_btn, "glc-btn-sm");
        exec_sh_btn.set_can_focus(false);
        let exec_user_entry = gtk::Entry::new();
        exec_user_entry.set_width_chars(14);
        exec_user_entry.set_placeholder_text(Some("User (optional)"));
        exec_pty_row.pack_start(&exec_bash_btn, false, false, 0);
        exec_pty_row.pack_start(&exec_sh_btn, false, false, 0);
        exec_pty_row.pack_end(&exec_user_entry, false, false, 0);

        let exec_cmd_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let exec_cmd_entry = gtk::Entry::new();
        exec_cmd_entry
            .set_placeholder_text(Some("Run command inside container (e.g. env, ps aux)…"));
        let exec_run_btn = gtk::Button::with_label("Run");
        add_class(&exec_run_btn, "glc-primary");
        exec_run_btn.set_can_focus(false);
        let exec_clear_btn = gtk::Button::with_label("Clear");
        add_class(&exec_clear_btn, "glc-btn-sm");
        exec_clear_btn.set_can_focus(false);
        exec_cmd_row.pack_start(&exec_cmd_entry, true, true, 0);
        exec_cmd_row.pack_start(&exec_run_btn, false, false, 0);
        exec_cmd_row.pack_start(&exec_clear_btn, false, false, 0);

        let exec_output_view = mono_view();
        exec_page.pack_start(&exec_hint_lbl, false, false, 0);
        exec_page.pack_start(&exec_pty_row, false, false, 2);
        exec_page.pack_start(&exec_cmd_row, false, false, 2);
        exec_page.pack_start(&scrolled(&exec_output_view), true, true, 2);
        insp_stack.add_named(&exec_page, InspectorTab::Exec.id());

        // Inspector 3: Files
        let files_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let files_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&files_bar, "glc-subbar");
        let files_up_btn = gtk::Button::with_label("Up");
        add_class(&files_up_btn, "glc-btn-sm");
        files_up_btn.set_can_focus(false);
        let files_path_entry = gtk::Entry::new();
        files_path_entry.set_text("/");
        let files_open_btn = gtk::Button::with_label("Open");
        add_class(&files_open_btn, "glc-btn-sm");
        files_open_btn.set_can_focus(false);
        files_bar.pack_start(&files_up_btn, false, false, 0);
        files_bar.pack_start(&files_path_entry, true, true, 0);
        files_bar.pack_start(&files_open_btn, false, false, 0);

        let files_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        files_paned.set_position(280);
        let files_list = gtk::ListBox::new();
        files_list.set_selection_mode(gtk::SelectionMode::Single);
        let files_empty = empty_lbl("Directory is empty or container is stopped.");
        files_list.set_placeholder(Some(&files_empty));

        let files_preview_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let files_preview_hdr = gtk::Label::new(Some("Click a file to preview its contents."));
        files_preview_hdr.set_halign(gtk::Align::Start);
        files_preview_hdr.set_margin_start(8);
        files_preview_hdr.set_margin_top(4);
        files_preview_hdr.set_margin_bottom(4);
        add_class(&files_preview_hdr, "glc-dim");
        let files_preview_view = mono_view();
        files_preview_box.pack_start(&files_preview_hdr, false, false, 0);
        files_preview_box.pack_start(&scrolled(&files_preview_view), true, true, 0);

        files_paned.pack1(&scrolled(&files_list), false, false);
        files_paned.pack2(&files_preview_box, true, false);
        files_page.pack_start(&files_bar, false, false, 0);
        files_page.pack_start(&files_paned, true, true, 0);
        insp_stack.add_named(&files_page, InspectorTab::Files.id());

        // Inspector 4: Inspect
        let inspect_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let inspect_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&inspect_bar, "glc-subbar");
        let inspect_filter_entry = gtk::SearchEntry::new();
        inspect_filter_entry.set_placeholder_text(Some("Filter JSON lines…"));
        let inspect_refresh_btn = gtk::Button::with_label("Refresh");
        add_class(&inspect_refresh_btn, "glc-btn-sm");
        inspect_refresh_btn.set_can_focus(false);
        inspect_bar.pack_start(&inspect_filter_entry, true, true, 0);
        inspect_bar.pack_end(&inspect_refresh_btn, false, false, 0);
        let inspect_view = mono_view();
        inspect_page.pack_start(&inspect_bar, false, false, 0);
        inspect_page.pack_start(&scrolled(&inspect_view), true, true, 0);
        insp_stack.add_named(&inspect_page, InspectorTab::Inspect.id());

        // Inspector 5: Stats
        let stats_page = gtk::Box::new(gtk::Orientation::Vertical, 6);
        stats_page.set_margin_top(6);
        stats_page.set_margin_start(8);
        stats_page.set_margin_end(8);
        stats_page.set_margin_bottom(6);
        let stats_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let stats_refresh_btn = gtk::Button::with_label("Refresh Stats");
        add_class(&stats_refresh_btn, "glc-btn-sm");
        stats_refresh_btn.set_can_focus(false);
        stats_bar.pack_start(&stats_refresh_btn, false, false, 0);

        let cards_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        cards_row.set_homogeneous(true);
        let (c_cpu, stats_cpu_val) = make_stat_card("CPU");
        let (c_mem, stats_mem_val) = make_stat_card("Memory");
        let (c_net, stats_net_val) = make_stat_card("Network I/O");
        let (c_blk, stats_block_val) = make_stat_card("Block I/O");
        let (c_pid, stats_pids_val) = make_stat_card("PIDs");
        for c in [&c_cpu, &c_mem, &c_net, &c_blk, &c_pid] {
            cards_row.pack_start(c, true, true, 0);
        }
        let stats_all_view = mono_view();
        stats_page.pack_start(&stats_bar, false, false, 0);
        stats_page.pack_start(&cards_row, false, false, 0);
        stats_page.pack_start(&scrolled(&stats_all_view), true, true, 0);
        insp_stack.add_named(&stats_page, InspectorTab::Stats.id());

        detail_box.pack_start(&detail_hdr, false, false, 0);
        detail_box.pack_start(&insp_bar, false, false, 0);
        detail_box.pack_start(&insp_stack, true, true, 0);
        detail_stack.add_named(&detail_box, "detail");
        detail_stack.set_visible_child_name("empty");

        containers_paned.pack1(&containers_sw, false, false);
        containers_paned.pack2(&detail_stack, true, false);
        main_stack.add_named(&containers_paned, DockerMainTab::Containers.id());

        // === Page 2: Compose ===
        let compose_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let compose_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&compose_bar, "glc-subbar");
        let compose_header_lbl = gtk::Label::new(Some("Docker Compose"));
        compose_header_lbl.set_halign(gtk::Align::Start);
        add_class(&compose_header_lbl, "glc-bold");
        let compose_up_btn = gtk::Button::with_label("Up -d");
        add_class(&compose_up_btn, "glc-primary");
        let compose_build_up_btn = gtk::Button::with_label("Build & Up");
        add_class(&compose_build_up_btn, "glc-btn-sm");
        let compose_restart_btn = gtk::Button::with_label("Restart");
        add_class(&compose_restart_btn, "glc-btn-sm");
        let compose_down_btn = gtk::Button::with_label("Down");
        add_class(&compose_down_btn, "glc-btn-sm");
        let compose_logs_btn = gtk::Button::with_label("Logs");
        add_class(&compose_logs_btn, "glc-btn-sm");
        for b in [
            &compose_up_btn,
            &compose_build_up_btn,
            &compose_restart_btn,
            &compose_down_btn,
            &compose_logs_btn,
        ] {
            b.set_can_focus(false);
        }
        compose_bar.pack_start(&compose_header_lbl, true, true, 4);
        compose_bar.pack_end(&compose_logs_btn, false, false, 0);
        compose_bar.pack_end(&compose_down_btn, false, false, 0);
        compose_bar.pack_end(&compose_restart_btn, false, false, 0);
        compose_bar.pack_end(&compose_build_up_btn, false, false, 0);
        compose_bar.pack_end(&compose_up_btn, false, false, 0);

        let compose_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        compose_paned.set_position(460);
        let compose_list = gtk::ListBox::new();
        compose_list.set_selection_mode(gtk::SelectionMode::Single);
        let compose_empty = empty_lbl("No compose.yaml / docker-compose.yml found in workspace.");
        compose_list.set_placeholder(Some(&compose_empty));
        let compose_output_view = mono_view();
        compose_paned.pack1(&scrolled(&compose_list), false, false);
        compose_paned.pack2(&scrolled(&compose_output_view), true, false);
        compose_page.pack_start(&compose_bar, false, false, 0);
        compose_page.pack_start(&compose_paned, true, true, 0);
        main_stack.add_named(&compose_page, DockerMainTab::Compose.id());

        // === Page 3/4/5: Images / Volumes / Networks (each paired with inspect output) ===
        let resource_inspect_hdr = gtk::Label::new(Some("Inspect Output"));
        resource_inspect_hdr.set_halign(gtk::Align::Start);
        resource_inspect_hdr.set_margin_start(8);
        resource_inspect_hdr.set_margin_top(4);
        resource_inspect_hdr.set_margin_bottom(4);
        add_class(&resource_inspect_hdr, "glc-dim");
        let resource_inspect_view = mono_view();

        let images_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let images_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&images_bar, "glc-subbar");
        let images_pull_btn = gtk::Button::with_label("Pull Image…");
        add_class(&images_pull_btn, "glc-primary");
        images_pull_btn.set_can_focus(false);
        images_bar.pack_start(&images_pull_btn, false, false, 0);
        let images_list = gtk::ListBox::new();
        images_list.set_selection_mode(gtk::SelectionMode::Single);
        let images_empty = empty_lbl("No container images found.");
        images_list.set_placeholder(Some(&images_empty));
        let images_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        images_paned.set_position(520);
        let res_insp_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        res_insp_box.pack_start(&resource_inspect_hdr, false, false, 0);
        res_insp_box.pack_start(&scrolled(&resource_inspect_view), true, true, 0);
        images_paned.pack1(&scrolled(&images_list), true, false);
        images_paned.pack2(&res_insp_box, false, false);
        images_page.pack_start(&images_bar, false, false, 0);
        images_page.pack_start(&images_paned, true, true, 0);
        main_stack.add_named(&images_page, DockerMainTab::Images.id());

        let volumes_list = gtk::ListBox::new();
        volumes_list.set_selection_mode(gtk::SelectionMode::Single);
        let volumes_empty = empty_lbl("No Docker volumes found.");
        volumes_list.set_placeholder(Some(&volumes_empty));
        main_stack.add_named(&scrolled(&volumes_list), DockerMainTab::Volumes.id());

        let networks_list = gtk::ListBox::new();
        networks_list.set_selection_mode(gtk::SelectionMode::Single);
        let networks_empty = empty_lbl("No Docker networks found.");
        networks_list.set_placeholder(Some(&networks_empty));
        main_stack.add_named(&scrolled(&networks_list), DockerMainTab::Networks.id());

        root.pack_start(&toolbar, false, false, 0);
        root.pack_start(&main_stack, true, true, 0);

        Self {
            root,
            runtime_combo,
            status_pill,
            search_entry,
            all_check,
            auto_refresh_check,
            refresh_btn,
            tab_containers_btn,
            tab_compose_btn,
            tab_images_btn,
            tab_volumes_btn,
            tab_networks_btn,
            main_stack,
            active_main_tab: Cell::new(DockerMainTab::Containers),
            containers_list,
            containers_empty,
            detail_stack,
            detail_placeholder,
            detail_title,
            detail_subtitle,
            detail_state_pill,
            detail_start_btn,
            detail_stop_btn,
            detail_restart_btn,
            detail_shell_btn,
            insp_logs_btn,
            insp_exec_btn,
            insp_files_btn,
            insp_inspect_btn,
            insp_stats_btn,
            insp_stack,
            active_insp_tab: Cell::new(InspectorTab::Logs),
            logs_follow_check,
            logs_ts_check,
            logs_tail_combo,
            logs_filter_entry,
            logs_clear_btn,
            logs_term_btn,
            logs_view,
            logs_scroll,
            raw_logs_lines: RefCell::new(Vec::new()),
            log_stream: RefCell::new(None),
            exec_bash_btn,
            exec_sh_btn,
            exec_user_entry,
            exec_cmd_entry,
            exec_run_btn,
            exec_clear_btn,
            exec_output_view,
            exec_hint_lbl,
            files_path_entry,
            files_up_btn,
            files_open_btn,
            files_list,
            files_empty,
            files_preview_hdr,
            files_preview_view,
            inspect_filter_entry,
            inspect_refresh_btn,
            inspect_view,
            inspect_raw_json: RefCell::new(String::new()),
            stats_refresh_btn,
            stats_cpu_val,
            stats_mem_val,
            stats_net_val,
            stats_block_val,
            stats_pids_val,
            stats_all_view,
            compose_header_lbl,
            compose_up_btn,
            compose_build_up_btn,
            compose_restart_btn,
            compose_down_btn,
            compose_logs_btn,
            compose_list,
            compose_empty,
            compose_output_view,
            images_pull_btn,
            images_list,
            volumes_list,
            networks_list,
            resource_inspect_view,
            resource_inspect_hdr,
            runtime: RefCell::new(initial_rt),
            containers: RefCell::new(Vec::new()),
            images: RefCell::new(Vec::new()),
            volumes: RefCell::new(Vec::new()),
            networks: RefCell::new(Vec::new()),
            compose_ps: RefCell::new(Vec::new()),
            selected_container_id: RefCell::new(None),
            files_entries: RefCell::new(Vec::new()),
            refresh_in_flight: Cell::new(false),
            initialized: Cell::new(false),
        }
    }

    pub fn client(&self) -> DockerClient {
        DockerClient::new(self.runtime.borrow().clone())
    }

    pub fn apply_labels(&self, app: &App) {
        self.refresh_btn.set_label(&app.t("dk-refresh"));
        self.all_check.set_label(&app.t("dk-all"));
        self.auto_refresh_check.set_label(&app.t("dk-auto-refresh"));
        self.search_entry
            .set_placeholder_text(Some(&app.t("dk-search-placeholder")));
        self.detail_start_btn.set_label(&app.t("dk-start"));
        self.detail_stop_btn.set_label(&app.t("dk-stop"));
        self.detail_restart_btn.set_label(&app.t("dk-restart"));
        self.detail_shell_btn.set_label(&app.t("dk-shell"));
        self.insp_logs_btn.set_label(&app.t("dk-sub-logs"));
        self.insp_exec_btn.set_label(&app.t("dk-sub-exec"));
        self.insp_files_btn.set_label(&app.t("dk-sub-files"));
        self.insp_inspect_btn.set_label(&app.t("dk-sub-inspect"));
        self.insp_stats_btn.set_label(&app.t("dk-sub-stats"));
        self.logs_follow_check.set_label(&app.t("dk-logs-follow"));
        self.logs_ts_check.set_label(&app.t("dk-logs-timestamps"));
        self.logs_clear_btn.set_label(&app.t("dk-logs-clear"));
        self.logs_term_btn.set_label(&app.t("dk-logs-open-term"));
        self.logs_filter_entry
            .set_placeholder_text(Some(&app.t("dk-logs-filter")));
        self.exec_bash_btn.set_label(&app.t("dk-exec-open-bash"));
        self.exec_sh_btn.set_label(&app.t("dk-exec-open-sh"));
        self.exec_cmd_entry
            .set_placeholder_text(Some(&app.t("dk-exec-cmd-placeholder")));
        self.exec_user_entry
            .set_placeholder_text(Some(&app.t("dk-exec-user-placeholder")));
        self.exec_run_btn.set_label(&app.t("dk-exec-run"));
        self.exec_clear_btn.set_label(&app.t("dk-logs-clear"));
        self.exec_hint_lbl.set_text(&app.t("dk-exec-hint"));
        self.files_up_btn.set_label(&app.t("dk-files-up"));
        self.files_open_btn.set_label(&app.t("dk-files-load"));
        self.files_empty.set_text(&app.t("dk-files-empty"));
        self.files_preview_hdr
            .set_text(&app.t("dk-files-select-hint"));
        self.stats_refresh_btn.set_label(&app.t("dk-stats-refresh"));
        self.compose_up_btn.set_label(&app.t("dk-compose-up"));
        self.compose_build_up_btn
            .set_label(&app.t("dk-compose-build-up"));
        self.compose_restart_btn
            .set_label(&app.t("dk-compose-restart"));
        self.compose_down_btn.set_label(&app.t("dk-compose-down"));
        self.compose_logs_btn.set_label(&app.t("dk-compose-logs"));
        self.compose_empty.set_text(&app.t("dk-compose-empty"));
        self.images_pull_btn.set_label(&app.t("dk-pull"));
        self.detail_placeholder
            .set_text(&app.t("dk-select-container-hint"));
        self.update_tab_counts(app);
    }

    fn update_tab_counts(&self, app: &App) {
        let c_cnt = self.containers.borrow().len();
        let i_cnt = self.images.borrow().len();
        let v_cnt = self.volumes.borrow().len();
        let n_cnt = self.networks.borrow().len();
        let svc_cnt: usize = app
            .state
            .borrow()
            .docker_compose
            .as_ref()
            .map(|p| p.services.len())
            .unwrap_or(0);
        self.tab_containers_btn
            .set_label(&format!("{} ({c_cnt})", app.t("dk-tab-containers")));
        self.tab_compose_btn
            .set_label(&format!("{} ({svc_cnt})", app.t("dk-tab-compose")));
        self.tab_images_btn
            .set_label(&format!("{} ({i_cnt})", app.t("dk-tab-images")));
        self.tab_volumes_btn
            .set_label(&format!("{} ({v_cnt})", app.t("dk-tab-volumes")));
        self.tab_networks_btn
            .set_label(&format!("{} ({n_cnt})", app.t("dk-tab-networks")));
    }

    fn switch_main_tab(&self, tab: DockerMainTab) {
        self.active_main_tab.set(tab);
        self.main_stack.set_visible_child_name(tab.id());
        set_class(
            &self.tab_containers_btn,
            "glc-active",
            tab == DockerMainTab::Containers,
        );
        set_class(
            &self.tab_compose_btn,
            "glc-active",
            tab == DockerMainTab::Compose,
        );
        set_class(
            &self.tab_images_btn,
            "glc-active",
            tab == DockerMainTab::Images,
        );
        set_class(
            &self.tab_volumes_btn,
            "glc-active",
            tab == DockerMainTab::Volumes,
        );
        set_class(
            &self.tab_networks_btn,
            "glc-active",
            tab == DockerMainTab::Networks,
        );
    }

    fn switch_inspector_tab(&self, app: &Rc<App>, tab: InspectorTab) {
        self.active_insp_tab.set(tab);
        self.insp_stack.set_visible_child_name(tab.id());
        set_class(&self.insp_logs_btn, "glc-active", tab == InspectorTab::Logs);
        set_class(&self.insp_exec_btn, "glc-active", tab == InspectorTab::Exec);
        set_class(
            &self.insp_files_btn,
            "glc-active",
            tab == InspectorTab::Files,
        );
        set_class(
            &self.insp_inspect_btn,
            "glc-active",
            tab == InspectorTab::Inspect,
        );
        set_class(
            &self.insp_stats_btn,
            "glc-active",
            tab == InspectorTab::Stats,
        );
        self.load_active_inspector(app);
    }

    pub fn ensure_loaded(&self, app: &Rc<App>) {
        if !self.initialized.get() {
            self.initialized.set(true);
            self.refresh_async(app);
        }
    }

    pub fn refresh_async(&self, app: &Rc<App>) {
        if self.refresh_in_flight.replace(true) {
            return;
        }
        let client = self.client();
        let include_all = self.all_check.is_active();
        let compose_file = {
            let root = app.state.borrow().workspace_root.clone();
            glcode_docker::discover_compose_files(&root)
                .into_iter()
                .next()
        };

        let (tx, rx) = mpsc::channel::<SnapshotData>();
        thread::spawn(move || {
            let version = client.engine_version().map_err(|e| e.to_string());
            let mut error: Option<String> = None;
            let containers = match client.list_containers(include_all) {
                Ok(c) => c,
                Err(e) => {
                    error = Some(e.to_string());
                    Vec::new()
                }
            };
            let images = client.list_images().unwrap_or_default();
            let volumes = client.list_volumes().unwrap_or_default();
            let networks = client.list_networks().unwrap_or_default();
            let compose_ps = compose_file
                .as_deref()
                .and_then(|p| client.compose_ps(p.to_str()).ok())
                .unwrap_or_default();
            let _ = tx.send(SnapshotData {
                version,
                containers,
                images,
                volumes,
                networks,
                compose_ps,
                error,
            });
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(snap) => {
                let p = &app_rc.panels.docker_panel;
                p.refresh_in_flight.set(false);
                match snap.version {
                    Ok(v) => {
                        p.status_pill.set_text(&format!(
                            "{} · v{}",
                            app_rc.t("dk-connected"),
                            v.version
                        ));
                        set_class(&p.status_pill, "glc-pill-ok", true);
                        set_class(&p.status_pill, "glc-pill-err", false);
                    }
                    Err(_) if snap.error.is_none() => {
                        p.status_pill.set_text(&app_rc.t("dk-connected"));
                        set_class(&p.status_pill, "glc-pill-ok", true);
                        set_class(&p.status_pill, "glc-pill-err", false);
                    }
                    Err(err) => {
                        p.status_pill.set_text(&app_rc.t("dk-disconnected"));
                        p.status_pill.set_tooltip_text(Some(&err));
                        set_class(&p.status_pill, "glc-pill-ok", false);
                        set_class(&p.status_pill, "glc-pill-err", true);
                    }
                }
                if let Some(err) = snap.error {
                    p.containers_empty.set_text(&err);
                } else {
                    p.containers_empty
                        .set_text("No containers match the current filter.");
                }
                *p.containers.borrow_mut() = snap.containers;
                *p.images.borrow_mut() = snap.images;
                *p.volumes.borrow_mut() = snap.volumes;
                *p.networks.borrow_mut() = snap.networks;
                *p.compose_ps.borrow_mut() = snap.compose_ps;

                p.update_tab_counts(&app_rc);
                p.rebuild_containers(&app_rc);
                p.rebuild_compose(&app_rc);
                p.rebuild_images(&app_rc);
                p.rebuild_volumes(&app_rc);
                p.rebuild_networks(&app_rc);
                p.sync_selected_container_header(&app_rc);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                app_rc.panels.docker_panel.refresh_in_flight.set(false);
                glib::ControlFlow::Break
            }
        });
    }

    fn stop_log_stream(&self) {
        if let Some(h) = self.log_stream.borrow_mut().take() {
            h.cancel();
        }
    }

    fn selected_container(&self) -> Option<ContainerInfo> {
        let id = self.selected_container_id.borrow().clone()?;
        self.containers
            .borrow()
            .iter()
            .find(|c| c.id == id || c.short_id == id)
            .cloned()
    }

    fn sync_selected_container_header(&self, _app: &Rc<App>) {
        let Some(c) = self.selected_container() else {
            self.detail_stack.set_visible_child_name("empty");
            self.stop_log_stream();
            return;
        };
        let name = c
            .names
            .first()
            .cloned()
            .unwrap_or_else(|| c.short_id.clone());
        self.detail_title.set_text(&name);
        let ports = format_ports(&c);
        let sub = if ports.is_empty() {
            format!("{}  ·  {}", c.image, c.short_id)
        } else {
            format!("{}  ·  {}  ·  {}", c.image, ports, c.short_id)
        };
        self.detail_subtitle.set_text(&sub);
        let running = c.state.eq_ignore_ascii_case("running");
        self.detail_state_pill.set_text(&c.state);
        set_class(&self.detail_state_pill, "glc-pill-ok", running);
        set_class(&self.detail_state_pill, "glc-pill-err", !running);
        self.detail_start_btn.set_sensitive(!running);
        self.detail_stop_btn.set_sensitive(running);
        self.detail_shell_btn.set_sensitive(running);
        self.detail_stack.set_visible_child_name("detail");
    }

    fn select_container(&self, app: &Rc<App>, container_id: String) {
        let changed = self.selected_container_id.borrow().as_deref() != Some(container_id.as_str());
        *self.selected_container_id.borrow_mut() = Some(container_id);
        self.sync_selected_container_header(app);
        if changed {
            self.raw_logs_lines.borrow_mut().clear();
            if let Some(buf) = self.logs_view.buffer() {
                buf.set_text("");
            }
            self.files_path_entry.set_text("/");
            self.load_active_inspector(app);
        }
    }

    fn load_active_inspector(&self, app: &Rc<App>) {
        let Some(c) = self.selected_container() else {
            return;
        };
        match self.active_insp_tab.get() {
            InspectorTab::Logs => self.start_logs_loader(app, &c.id),
            InspectorTab::Exec => {}
            InspectorTab::Files => {
                let path = self.files_path_entry.text().to_string();
                self.load_container_files(app, &c.id, &path);
            }
            InspectorTab::Inspect => self.load_container_inspect(app, &c.id),
            InspectorTab::Stats => self.load_container_stats(app, &c.id),
        }
    }

    fn start_logs_loader(&self, app: &Rc<App>, container_id: &str) {
        self.stop_log_stream();
        self.raw_logs_lines.borrow_mut().clear();
        if let Some(buf) = self.logs_view.buffer() {
            buf.set_text("Loading logs…\n");
        }
        let follow = self.logs_follow_check.is_active();
        let timestamps = self.logs_ts_check.is_active();
        let tail = match self.logs_tail_combo.active_id().as_deref() {
            Some("100") => Some(100),
            Some("500") => Some(500),
            Some("2000") => Some(2000),
            _ => None,
        };
        let spec = self
            .client()
            .logs_command_with_options(container_id, follow, timestamps, tail);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        *self.log_stream.borrow_mut() = Some(LogStreamHandle { stop });

        let (tx, rx) = mpsc::channel::<String>();
        let target_id = container_id.to_string();

        thread::spawn(move || {
            let mut cmd = Command::new(&spec.program);
            cmd.args(&spec.args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for (k, v) in &spec.env {
                cmd.env(k, v);
            }
            let Ok(mut child) = cmd.spawn() else {
                let _ = tx.send("Failed to spawn docker logs process.".into());
                return;
            };
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            let tx_err = tx.clone();
            let stop_err = Arc::clone(&stop_bg);
            let err_thread = stderr.map(|se| {
                thread::spawn(move || {
                    let reader = BufReader::new(se);
                    for line in reader.lines().map_while(Result::ok) {
                        if stop_err.load(Ordering::Relaxed) {
                            break;
                        }
                        if tx_err
                            .send(glcode_core::security::mask_secrets(&line))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            });

            if let Some(so) = stdout {
                let reader = BufReader::new(so);
                for line in reader.lines().map_while(Result::ok) {
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    if tx.send(glcode_core::security::mask_secrets(&line)).is_err() {
                        break;
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = err_thread {
                let _ = h.join();
            }
        });

        let app_rc = Rc::clone(app);
        let cleared_loading = Cell::new(false);
        glib::timeout_add_local(Duration::from_millis(80), move || {
            let p = &app_rc.panels.docker_panel;
            if p.selected_container_id.borrow().as_deref() != Some(target_id.as_str()) {
                return glib::ControlFlow::Break;
            }
            let mut batch = Vec::new();
            for _ in 0..200 {
                match rx.try_recv() {
                    Ok(line) => batch.push(line),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !batch.is_empty() {
                            if !cleared_loading.replace(true) {
                                if let Some(buf) = p.logs_view.buffer() {
                                    buf.set_text("");
                                }
                            }
                            p.append_log_lines(&batch);
                        } else if !cleared_loading.get() {
                            if let Some(buf) = p.logs_view.buffer() {
                                buf.set_text("(no log output)");
                            }
                        }
                        return glib::ControlFlow::Break;
                    }
                }
            }
            if !batch.is_empty() {
                if !cleared_loading.replace(true) {
                    if let Some(buf) = p.logs_view.buffer() {
                        buf.set_text("");
                    }
                }
                p.append_log_lines(&batch);
            }
            glib::ControlFlow::Continue
        });
    }

    fn append_log_lines(&self, lines: &[String]) {
        let mut raw = self.raw_logs_lines.borrow_mut();
        raw.extend(lines.iter().cloned());
        const MAX_LINES: usize = 6000;
        if raw.len() > MAX_LINES {
            let drop_n = raw.len() - MAX_LINES;
            raw.drain(..drop_n);
            drop(raw);
            self.refilter_logs_view();
            return;
        }
        drop(raw);

        let filter = self.logs_filter_entry.text().to_ascii_lowercase();
        let Some(buf) = self.logs_view.buffer() else {
            return;
        };
        let mut end = buf.end_iter();
        let mut appended = false;
        for line in lines {
            if filter.is_empty() || line.to_ascii_lowercase().contains(&filter) {
                buf.insert(&mut end, line);
                buf.insert(&mut end, "\n");
                appended = true;
            }
        }
        if appended && self.logs_follow_check.is_active() {
            let adj = self.logs_scroll.vadjustment();
            adj.set_value((adj.upper() - adj.page_size()).max(adj.lower()));
        }
    }

    fn refilter_logs_view(&self) {
        let filter = self.logs_filter_entry.text().to_ascii_lowercase();
        let raw = self.raw_logs_lines.borrow();
        let mut text = String::new();
        for line in raw.iter() {
            if filter.is_empty() || line.to_ascii_lowercase().contains(&filter) {
                text.push_str(line);
                text.push('\n');
            }
        }
        if let Some(buf) = self.logs_view.buffer() {
            buf.set_text(&text);
        }
    }

    fn open_container_shell(&self, app: &Rc<App>, container_id: &str, name: &str, shell: &str) {
        let user = self.exec_user_entry.text().trim().to_string();
        let user_opt = if user.is_empty() {
            None
        } else {
            Some(user.as_str())
        };
        let spec = self
            .client()
            .exec_shell_command(container_id, shell, user_opt);
        let cwd = app.state.borrow().workspace_root.clone();
        let title = format!("docker:{name}");
        TerminalView::open_command_tab(app, &cwd, &spec.program, spec.args, spec.env, &title);
    }

    fn run_one_shot_exec(&self, app: &Rc<App>) {
        let Some(c) = self.selected_container() else {
            return;
        };
        let cmd_text = self.exec_cmd_entry.text().trim().to_string();
        if cmd_text.is_empty() {
            return;
        }
        let user = self.exec_user_entry.text().trim().to_string();
        let client = self.client();
        let cid = c.id.clone();

        if let Some(buf) = self.exec_output_view.buffer() {
            let mut end = buf.end_iter();
            buf.insert(&mut end, &format!("$ {cmd_text}\n"));
        }

        let (tx, rx) = mpsc::channel::<Result<(i32, String), String>>();
        thread::spawn(move || {
            let u = if user.is_empty() {
                None
            } else {
                Some(user.as_str())
            };
            let res = client
                .exec_capture(&cid, &cmd_text, u)
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(res) => {
                if let Some(buf) = app_rc.panels.docker_panel.exec_output_view.buffer() {
                    let mut end = buf.end_iter();
                    match res {
                        Ok((code, out)) => {
                            if !out.is_empty() {
                                buf.insert(&mut end, &out);
                                if !out.ends_with('\n') {
                                    buf.insert(&mut end, "\n");
                                }
                            }
                            if code != 0 {
                                buf.insert(&mut end, &format!("[exit code {code}]\n"));
                            }
                            buf.insert(&mut end, "\n");
                        }
                        Err(e) => {
                            buf.insert(&mut end, &format!("Error: {e}\n\n"));
                        }
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn load_container_files(&self, app: &Rc<App>, container_id: &str, path: &str) {
        let dir = if path.trim().is_empty() {
            "/".to_string()
        } else {
            path.trim().to_string()
        };
        let client = self.client();
        let cid = container_id.to_string();
        let (tx, rx) = mpsc::channel::<Result<Vec<ContainerFileEntry>, String>>();
        thread::spawn(move || {
            let res = client
                .list_files_in_container(&cid, &dir)
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.docker_panel;
                clear_list(&p.files_list);
                match res {
                    Ok(mut entries) => {
                        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
                        let theme = app_rc.state.borrow().theme.clone();
                        let scale = p.root.scale_factor();
                        for (idx, e) in entries.iter().enumerate() {
                            let h = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                            h.set_margin_top(2);
                            h.set_margin_bottom(2);
                            h.set_margin_start(6);
                            h.set_margin_end(6);
                            let icon = icon_image(
                                if e.is_dir {
                                    IconId::Folder
                                } else {
                                    IconId::FileCode
                                },
                                if e.is_dir {
                                    &theme.ui.accent
                                } else {
                                    &theme.ui.text_muted
                                },
                                13,
                                scale,
                            );
                            let name = gtk::Label::new(Some(&e.name));
                            name.set_halign(gtk::Align::Start);
                            name.set_ellipsize(pango::EllipsizeMode::End);
                            let meta = gtk::Label::new(Some(&format!(
                                "{}  {}",
                                e.permissions,
                                if e.is_dir {
                                    "dir".to_string()
                                } else {
                                    format_bytes_human(e.size as i64)
                                }
                            )));
                            add_class(&meta, "glc-dim");
                            h.pack_start(&icon, false, false, 0);
                            h.pack_start(&name, true, true, 0);
                            h.pack_end(&meta, false, false, 0);
                            let row = gtk::ListBoxRow::new();
                            row.set_widget_name(&idx.to_string());
                            row.add(&h);
                            p.files_list.add(&row);
                        }
                        *p.files_entries.borrow_mut() = entries;
                        p.files_list.show_all();
                    }
                    Err(e) => {
                        p.files_empty.set_text(&e);
                        p.files_entries.borrow_mut().clear();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn preview_container_file(&self, app: &Rc<App>, container_id: &str, path: &str) {
        self.files_preview_hdr.set_text(path);
        if let Some(buf) = self.files_preview_view.buffer() {
            buf.set_text("Loading file…");
        }
        let client = self.client();
        let cid = container_id.to_string();
        let pth = path.to_string();
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let res = client
                .read_file_in_container(&cid, &pth, 256 * 1024)
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(res) => {
                if let Some(buf) = app_rc.panels.docker_panel.files_preview_view.buffer() {
                    match res {
                        Ok(content) => buf.set_text(&content),
                        Err(e) => buf.set_text(&format!("Failed to read file: {e}")),
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn load_container_inspect(&self, app: &Rc<App>, container_id: &str) {
        if let Some(buf) = self.inspect_view.buffer() {
            buf.set_text("Loading docker inspect…");
        }
        let client = self.client();
        let cid = container_id.to_string();
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let res = client
                .inspect(&cid)
                .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.docker_panel;
                match res {
                    Ok(pretty) => {
                        *p.inspect_raw_json.borrow_mut() = pretty;
                        p.refilter_inspect_view();
                    }
                    Err(e) => {
                        *p.inspect_raw_json.borrow_mut() = format!("Error: {e}");
                        p.refilter_inspect_view();
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn refilter_inspect_view(&self) {
        let q = self.inspect_filter_entry.text().to_ascii_lowercase();
        let raw = self.inspect_raw_json.borrow();
        let Some(buf) = self.inspect_view.buffer() else {
            return;
        };
        if q.is_empty() {
            buf.set_text(&raw);
        } else {
            let filtered: Vec<&str> = raw
                .lines()
                .filter(|l| l.to_ascii_lowercase().contains(&q))
                .collect();
            buf.set_text(&filtered.join("\n"));
        }
    }

    fn load_container_stats(&self, app: &Rc<App>, container_id: &str) {
        let client = self.client();
        let cid = container_id.to_string();
        let (tx, rx) = mpsc::channel::<Result<Vec<ContainerStats>, String>>();
        thread::spawn(move || {
            let res = client.container_stats(None).map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                let p = &app_rc.panels.docker_panel;
                match res {
                    Ok(list) => {
                        let short: String = cid.chars().take(12).collect();
                        if let Some(st) = list.iter().find(|s| {
                            s.id == cid || s.id.starts_with(&short) || cid.starts_with(&s.id)
                        }) {
                            p.stats_cpu_val.set_text(&st.cpu_perc);
                            p.stats_mem_val
                                .set_text(&format!("{} ({})", st.mem_usage, st.mem_perc));
                            p.stats_net_val.set_text(&st.net_io);
                            p.stats_block_val.set_text(&st.block_io);
                            p.stats_pids_val.set_text(&st.pids);
                        } else {
                            p.stats_cpu_val.set_text("stopped");
                            p.stats_mem_val.set_text("—");
                            p.stats_net_val.set_text("—");
                            p.stats_block_val.set_text("—");
                            p.stats_pids_val.set_text("0");
                        }
                        let mut table = String::from(
                            "NAME                       CPU       MEM USAGE                    NET I/O             PIDS\n",
                        );
                        table.push_str(
                            "--------------------------------------------------------------------------------------------\n",
                        );
                        for s in &list {
                            table.push_str(&format!(
                                "{:<26} {:<9} {:<28} {:<19} {}\n",
                                s.name, s.cpu_perc, s.mem_usage, s.net_io, s.pids
                            ));
                        }
                        if let Some(buf) = p.stats_all_view.buffer() {
                            buf.set_text(&table);
                        }
                    }
                    Err(e) => {
                        if let Some(buf) = p.stats_all_view.buffer() {
                            buf.set_text(&format!("Failed to load stats: {e}"));
                        }
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn run_container_action(&self, app: &Rc<App>, action: &'static str, target: String) {
        let client = self.client();
        app.set_status_notice(&format!("docker {action} {target}…"));
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let res = match action {
                "start" => client.start(&target),
                "stop" => client.stop(&target),
                "restart" => client.restart(&target),
                "rm" => client.remove(&target, true),
                "rmi" => client.remove_image(&target, true),
                "vol-rm" => client.remove_volume(&target, false),
                "net-rm" => client.remove_network(&target),
                "pull" => client.pull_image(&target),
                _ => Ok(String::new()),
            }
            .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
            Ok(res) => {
                match res {
                    Ok(_) => app_rc.set_status_notice(&format!("Docker: {action} completed")),
                    Err(e) => app_rc.set_status_notice(&format!("Docker {action} failed: {e}")),
                }
                app_rc.panels.docker_panel.refresh_async(&app_rc);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn inspect_resource_async(&self, app: &Rc<App>, label: String, target: String) {
        self.resource_inspect_hdr
            .set_text(&format!("Inspect: {label}"));
        if let Some(buf) = self.resource_inspect_view.buffer() {
            buf.set_text("Loading inspect…");
        }
        let client = self.client();
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let res = client
                .inspect(&target)
                .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(res) => {
                if let Some(buf) = app_rc.panels.docker_panel.resource_inspect_view.buffer() {
                    match res {
                        Ok(s) => buf.set_text(&s),
                        Err(e) => buf.set_text(&format!("Error: {e}")),
                    }
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn rebuild_containers(&self, app: &Rc<App>) {
        clear_list(&self.containers_list);
        let q = self.search_entry.text().trim().to_ascii_lowercase();
        let containers = self.containers.borrow().clone();
        let theme = app.state.borrow().theme.clone();
        let scale = self.root.scale_factor();
        let sel_id = self.selected_container_id.borrow().clone();

        let mut selected_row: Option<gtk::ListBoxRow> = None;

        for c in containers {
            let name = c
                .names
                .first()
                .cloned()
                .unwrap_or_else(|| c.short_id.clone());
            if !q.is_empty()
                && !name.to_ascii_lowercase().contains(&q)
                && !c.image.to_ascii_lowercase().contains(&q)
                && !c.short_id.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            let running = c.state.eq_ignore_ascii_case("running");

            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            outer.set_margin_top(4);
            outer.set_margin_bottom(4);
            outer.set_margin_start(6);
            outer.set_margin_end(6);

            let dot = gtk::Label::new(Some("●"));
            add_class(
                &dot,
                if running {
                    "glc-dot-ok"
                } else {
                    "glc-dot-muted"
                },
            );
            dot.set_valign(gtk::Align::Center);

            let info = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let top_l = gtk::Label::new(Some(&name));
            top_l.set_halign(gtk::Align::Start);
            top_l.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&top_l, "glc-bold");

            let ports = format_ports(&c);
            let meta_txt = if ports.is_empty() {
                format!("{}  ·  {}", c.image, c.status)
            } else {
                format!("{}  ·  {}  ·  {}", c.image, ports, c.status)
            };
            let sub_l = gtk::Label::new(Some(&meta_txt));
            sub_l.set_halign(gtk::Align::Start);
            sub_l.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&sub_l, "glc-dim");

            info.pack_start(&top_l, false, false, 0);
            info.pack_start(&sub_l, false, false, 0);

            let btns = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            btns.set_valign(gtk::Align::Center);

            let make_icon_btn = |icon: IconId, color: &str, tip: &str| -> gtk::Button {
                let b = gtk::Button::new();
                b.add(&icon_image(icon, color, 13, scale));
                b.set_relief(gtk::ReliefStyle::None);
                b.set_can_focus(false);
                add_class(&b, "glc-icon");
                b.set_tooltip_text(Some(tip));
                b
            };

            let toggle_btn = if running {
                make_icon_btn(IconId::Stop, &theme.ui.warning, &app.t("dk-stop"))
            } else {
                make_icon_btn(IconId::Play, &theme.ui.success, &app.t("dk-start"))
            };
            {
                let app_rc = Rc::clone(app);
                let cid = c.id.clone();
                let act = if running { "stop" } else { "start" };
                toggle_btn.connect_clicked(move |_| {
                    app_rc
                        .panels
                        .docker_panel
                        .run_container_action(&app_rc, act, cid.clone());
                });
            }

            let restart_btn =
                make_icon_btn(IconId::Refresh, &theme.ui.text_muted, &app.t("dk-restart"));
            {
                let app_rc = Rc::clone(app);
                let cid = c.id.clone();
                restart_btn.connect_clicked(move |_| {
                    app_rc.panels.docker_panel.run_container_action(
                        &app_rc,
                        "restart",
                        cid.clone(),
                    );
                });
            }

            let sh_btn = make_icon_btn(IconId::Terminal, &theme.ui.accent, &app.t("dk-shell"));
            sh_btn.set_sensitive(running);
            {
                let app_rc = Rc::clone(app);
                let cid = c.id.clone();
                let cname = name.clone();
                sh_btn.connect_clicked(move |_| {
                    app_rc
                        .panels
                        .docker_panel
                        .open_container_shell(&app_rc, &cid, &cname, "auto");
                });
            }

            let rm_btn = make_icon_btn(IconId::Trash, &theme.ui.error, &app.t("dk-remove"));
            {
                let app_rc = Rc::clone(app);
                let cid = c.id.clone();
                let cname = name.clone();
                rm_btn.connect_clicked(move |_| {
                    let msg = app_rc.t_args("dk-confirm-remove", &[("name", &cname)]);
                    if confirm_remove_dialog(&app_rc.window, &msg, &app_rc.t("dk-remove")) {
                        app_rc
                            .panels
                            .docker_panel
                            .run_container_action(&app_rc, "rm", cid.clone());
                    }
                });
            }

            btns.pack_start(&toggle_btn, false, false, 0);
            btns.pack_start(&restart_btn, false, false, 0);
            btns.pack_start(&sh_btn, false, false, 0);
            btns.pack_start(&rm_btn, false, false, 0);

            outer.pack_start(&dot, false, false, 0);
            outer.pack_start(&info, true, true, 0);
            outer.pack_end(&btns, false, false, 0);

            let row = gtk::ListBoxRow::new();
            row.set_widget_name(&c.id);
            row.add(&outer);
            if sel_id.as_deref() == Some(c.id.as_str()) {
                selected_row = Some(row.clone());
            }
            self.containers_list.add(&row);
        }

        self.containers_list.show_all();
        if let Some(row) = selected_row {
            self.containers_list.select_row(Some(&row));
        }
    }

    fn rebuild_compose(&self, app: &Rc<App>) {
        clear_list(&self.compose_list);
        let (compose_opt, root) = {
            let wb = app.state.borrow();
            (wb.docker_compose.clone(), wb.workspace_root.clone())
        };
        let rel = glcode_docker::discover_compose_files(&root)
            .into_iter()
            .next()
            .and_then(|p| {
                p.strip_prefix(&root)
                    .ok()
                    .map(|r| r.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "compose.yaml".to_string());
        let live_ps = self.compose_ps.borrow().clone();
        let has_compose = compose_opt.is_some();
        for b in [
            &self.compose_up_btn,
            &self.compose_build_up_btn,
            &self.compose_restart_btn,
            &self.compose_down_btn,
            &self.compose_logs_btn,
        ] {
            b.set_sensitive(has_compose);
        }
        if let Some(proj) = compose_opt {
            let name = proj.name.as_deref().unwrap_or(rel.as_str());
            self.compose_header_lbl
                .set_text(&format!("{name}  ({rel})"));
            for svc in proj.services {
                let live = live_ps.iter().find(|c| {
                    c.names
                        .iter()
                        .any(|n| n.contains(&svc.name) || n == &svc.name)
                });
                let running = live.is_some_and(|c| c.state.eq_ignore_ascii_case("running"));

                let outer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                outer.set_margin_top(4);
                outer.set_margin_bottom(4);
                outer.set_margin_start(8);
                outer.set_margin_end(8);

                let dot = gtk::Label::new(Some("●"));
                add_class(
                    &dot,
                    if running {
                        "glc-dot-ok"
                    } else {
                        "glc-dot-muted"
                    },
                );

                let info = gtk::Box::new(gtk::Orientation::Vertical, 1);
                let title = gtk::Label::new(Some(&svc.name));
                title.set_halign(gtk::Align::Start);
                add_class(&title, "glc-bold");

                let img = svc
                    .image
                    .clone()
                    .or_else(|| svc.build.as_ref().map(|b| format!("build: {}", b.context)))
                    .unwrap_or_else(|| "custom".into());
                let ports: Vec<String> = svc
                    .ports
                    .iter()
                    .map(|p| match &p.host_port {
                        Some(hp) => format!("{hp}→{}", p.container_port),
                        None => p.container_port.clone(),
                    })
                    .collect();
                let status_str = live
                    .map(|c| c.status.clone())
                    .unwrap_or_else(|| "not running".into());
                let sub_txt = if ports.is_empty() {
                    format!("{img}  ·  {status_str}")
                } else {
                    format!("{img}  ·  {}  ·  {status_str}", ports.join(", "))
                };
                let sub = gtk::Label::new(Some(&sub_txt));
                sub.set_halign(gtk::Align::Start);
                sub.set_ellipsize(pango::EllipsizeMode::End);
                add_class(&sub, "glc-dim");

                info.pack_start(&title, false, false, 0);
                info.pack_start(&sub, false, false, 0);

                let actions = gtk::Box::new(gtk::Orientation::Horizontal, 3);
                let up_b = gtk::Button::with_label(&app.t("dk-compose-up"));
                add_class(&up_b, "glc-btn-sm");
                up_b.set_can_focus(false);
                {
                    let app_rc = Rc::clone(app);
                    let rel_c = rel.clone();
                    let svc_name = svc.name.clone();
                    up_b.connect_clicked(move |_| {
                        app_rc.panels.docker_panel.run_compose_op(
                            &app_rc,
                            &rel_c,
                            "up",
                            Some(svc_name.clone()),
                        );
                    });
                }

                let logs_b = gtk::Button::with_label(&app.t("dk-compose-logs"));
                add_class(&logs_b, "glc-btn-sm");
                logs_b.set_can_focus(false);
                {
                    let app_rc = Rc::clone(app);
                    let rel_c = rel.clone();
                    let svc_name = svc.name.clone();
                    logs_b.connect_clicked(move |_| {
                        let cwd = app_rc.state.borrow().workspace_root.clone();
                        let file_abs = cwd.join(&rel_c);
                        let spec = app_rc.panels.docker_panel.client().compose_logs_command(
                            file_abs.to_str(),
                            Some(&svc_name),
                            true,
                            Some(200),
                        );
                        TerminalView::open_command_tab(
                            &app_rc,
                            &cwd,
                            &spec.program,
                            spec.args,
                            spec.env,
                            &format!("logs:{svc_name}"),
                        );
                    });
                }

                let sh_b = gtk::Button::with_label(&app.t("dk-shell"));
                add_class(&sh_b, "glc-btn-sm");
                sh_b.set_can_focus(false);
                sh_b.set_sensitive(live.is_some());
                if let Some(c) = live {
                    let app_rc = Rc::clone(app);
                    let cid = c.id.clone();
                    let svc_name = svc.name.clone();
                    sh_b.connect_clicked(move |_| {
                        app_rc
                            .panels
                            .docker_panel
                            .open_container_shell(&app_rc, &cid, &svc_name, "auto");
                    });
                }

                let open_b = gtk::Button::with_label(&format!(":{line}", line = svc.line));
                add_class(&open_b, "glc-btn-sm");
                open_b.set_can_focus(false);
                open_b.set_tooltip_text(Some(&format!("{rel}:{}", svc.line)));
                {
                    let app_rc = Rc::clone(app);
                    let rel_c = rel.clone();
                    let line = svc.line;
                    open_b.connect_clicked(move |_| {
                        app_rc.open_file(&rel_c, Some(line));
                    });
                }

                actions.pack_start(&up_b, false, false, 0);
                actions.pack_start(&logs_b, false, false, 0);
                actions.pack_start(&sh_b, false, false, 0);
                actions.pack_start(&open_b, false, false, 0);

                outer.pack_start(&dot, false, false, 0);
                outer.pack_start(&info, true, true, 0);
                outer.pack_end(&actions, false, false, 0);

                let row = gtk::ListBoxRow::new();
                row.add(&outer);
                self.compose_list.add(&row);
            }
        } else {
            self.compose_header_lbl.set_text("Docker Compose");
        }
        self.compose_list.show_all();
    }

    fn run_compose_op(&self, app: &Rc<App>, rel: &str, op: &'static str, svc: Option<String>) {
        // `up`/`build` run whatever the repository's compose file says (privileged containers,
        // host mounts, build scripts).
        if matches!(op, "up" | "build-up" | "restart") && !app.require_trust("docker compose") {
            return;
        }
        let abs = app.state.borrow().workspace_root.join(rel);
        let client = self.client();
        if let Some(buf) = self.compose_output_view.buffer() {
            buf.set_text(&format!(
                "Running docker compose {op} {}…\n",
                svc.as_deref().unwrap_or("(all services)")
            ));
        }
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        thread::spawn(move || {
            let f = abs.to_str();
            let svcs: Vec<&str> = svc.iter().map(String::as_str).collect();
            let res = match op {
                "up" => client.compose_up(f, &svcs, true),
                "build-up" => client.compose_up_build(f, &svcs),
                "restart" => client.compose_restart(f, &svcs),
                "down" => client.compose_down(f, false),
                _ => Ok(String::new()),
            }
            .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        let app_rc = Rc::clone(app);
        glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
            Ok(res) => {
                if let Some(buf) = app_rc.panels.docker_panel.compose_output_view.buffer() {
                    match res {
                        Ok(out) => buf.set_text(&if out.trim().is_empty() {
                            "Compose command finished successfully.".to_string()
                        } else {
                            glcode_core::security::mask_secrets(&out)
                        }),
                        Err(e) => buf.set_text(&format!("Error:\n{e}")),
                    }
                }
                app_rc.panels.docker_panel.refresh_async(&app_rc);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        });
    }

    fn rebuild_images(&self, app: &Rc<App>) {
        clear_list(&self.images_list);
        let q = self.search_entry.text().trim().to_ascii_lowercase();
        let images = self.images.borrow().clone();
        for img in images {
            let tag = img
                .repo_tags
                .first()
                .cloned()
                .unwrap_or_else(|| "<none>:<none>".into());
            let short_id: String = img
                .id
                .trim_start_matches("sha256:")
                .chars()
                .take(12)
                .collect();
            if !q.is_empty()
                && !tag.to_ascii_lowercase().contains(&q)
                && !short_id.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            outer.set_margin_top(4);
            outer.set_margin_bottom(4);
            outer.set_margin_start(8);
            outer.set_margin_end(8);

            let info = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let t_lbl = gtk::Label::new(Some(&tag));
            t_lbl.set_halign(gtk::Align::Start);
            t_lbl.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&t_lbl, "glc-bold");
            let sub = gtk::Label::new(Some(&format!(
                "{short_id}  ·  {}",
                format_bytes_human(img.size_bytes)
            )));
            sub.set_halign(gtk::Align::Start);
            add_class(&sub, "glc-dim");
            info.pack_start(&t_lbl, false, false, 0);
            info.pack_start(&sub, false, false, 0);

            let run_b = gtk::Button::with_label(&app.t("dk-run-container"));
            add_class(&run_b, "glc-primary");
            run_b.set_can_focus(false);
            {
                let app_rc = Rc::clone(app);
                let img_ref = if tag == "<none>:<none>" {
                    img.id.clone()
                } else {
                    tag.clone()
                };
                run_b.connect_clicked(move |_| {
                    app_rc
                        .panels
                        .docker_panel
                        .show_run_container_dialog(&app_rc, &img_ref);
                });
            }

            let insp_b = gtk::Button::with_label(&app.t("dk-inspect"));
            add_class(&insp_b, "glc-btn-sm");
            insp_b.set_can_focus(false);
            {
                let app_rc = Rc::clone(app);
                let id_c = img.id.clone();
                let tag_c = tag.clone();
                insp_b.connect_clicked(move |_| {
                    app_rc.panels.docker_panel.inspect_resource_async(
                        &app_rc,
                        tag_c.clone(),
                        id_c.clone(),
                    );
                });
            }

            let rm_b = gtk::Button::with_label(&app.t("dk-remove"));
            add_class(&rm_b, "glc-btn-sm");
            rm_b.set_can_focus(false);
            {
                let app_rc = Rc::clone(app);
                let id_c = img.id.clone();
                let tag_c = tag.clone();
                rm_b.connect_clicked(move |_| {
                    let msg = app_rc.t_args("dk-confirm-remove", &[("name", &tag_c)]);
                    if confirm_remove_dialog(&app_rc.window, &msg, &app_rc.t("dk-remove")) {
                        app_rc.panels.docker_panel.run_container_action(
                            &app_rc,
                            "rmi",
                            id_c.clone(),
                        );
                    }
                });
            }

            outer.pack_start(&info, true, true, 0);
            outer.pack_end(&rm_b, false, false, 0);
            outer.pack_end(&insp_b, false, false, 2);
            outer.pack_end(&run_b, false, false, 2);
            let row = gtk::ListBoxRow::new();
            row.add(&outer);
            self.images_list.add(&row);
        }
        self.images_list.show_all();
    }

    fn rebuild_volumes(&self, app: &Rc<App>) {
        clear_list(&self.volumes_list);
        let q = self.search_entry.text().trim().to_ascii_lowercase();
        for vol in self.volumes.borrow().clone() {
            if !q.is_empty() && !vol.name.to_ascii_lowercase().contains(&q) {
                continue;
            }
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            outer.set_margin_top(4);
            outer.set_margin_bottom(4);
            outer.set_margin_start(8);
            outer.set_margin_end(8);
            let info = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let name = gtk::Label::new(Some(&vol.name));
            name.set_halign(gtk::Align::Start);
            add_class(&name, "glc-bold");
            let sub = gtk::Label::new(Some(&format!("{}  ·  {}", vol.driver, vol.mountpoint)));
            sub.set_halign(gtk::Align::Start);
            sub.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&sub, "glc-dim");
            info.pack_start(&name, false, false, 0);
            info.pack_start(&sub, false, false, 0);

            let rm_b = gtk::Button::with_label(&app.t("dk-remove"));
            add_class(&rm_b, "glc-btn-sm");
            rm_b.set_can_focus(false);
            {
                let app_rc = Rc::clone(app);
                let vname = vol.name.clone();
                rm_b.connect_clicked(move |_| {
                    let msg = app_rc.t_args("dk-confirm-remove", &[("name", &vname)]);
                    if confirm_remove_dialog(&app_rc.window, &msg, &app_rc.t("dk-remove")) {
                        app_rc.panels.docker_panel.run_container_action(
                            &app_rc,
                            "vol-rm",
                            vname.clone(),
                        );
                    }
                });
            }

            outer.pack_start(&info, true, true, 0);
            outer.pack_end(&rm_b, false, false, 0);
            let row = gtk::ListBoxRow::new();
            row.add(&outer);
            self.volumes_list.add(&row);
        }
        self.volumes_list.show_all();
    }

    fn rebuild_networks(&self, app: &Rc<App>) {
        clear_list(&self.networks_list);
        let q = self.search_entry.text().trim().to_ascii_lowercase();
        for net in self.networks.borrow().clone() {
            if !q.is_empty() && !net.name.to_ascii_lowercase().contains(&q) {
                continue;
            }
            let outer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            outer.set_margin_top(4);
            outer.set_margin_bottom(4);
            outer.set_margin_start(8);
            outer.set_margin_end(8);
            let info = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let name = gtk::Label::new(Some(&net.name));
            name.set_halign(gtk::Align::Start);
            add_class(&name, "glc-bold");
            let short_id: String = net.id.chars().take(12).collect();
            let sub = gtk::Label::new(Some(&format!(
                "{}  ·  {}  ·  {short_id}",
                net.driver, net.scope
            )));
            sub.set_halign(gtk::Align::Start);
            add_class(&sub, "glc-dim");
            info.pack_start(&name, false, false, 0);
            info.pack_start(&sub, false, false, 0);

            let rm_b = gtk::Button::with_label(&app.t("dk-remove"));
            add_class(&rm_b, "glc-btn-sm");
            rm_b.set_can_focus(false);
            rm_b.set_sensitive(!matches!(net.name.as_str(), "bridge" | "host" | "none"));
            {
                let app_rc = Rc::clone(app);
                let nid = net.id.clone();
                let nname = net.name.clone();
                rm_b.connect_clicked(move |_| {
                    let msg = app_rc.t_args("dk-confirm-remove", &[("name", &nname)]);
                    if confirm_remove_dialog(&app_rc.window, &msg, &app_rc.t("dk-remove")) {
                        app_rc.panels.docker_panel.run_container_action(
                            &app_rc,
                            "net-rm",
                            nid.clone(),
                        );
                    }
                });
            }

            outer.pack_start(&info, true, true, 0);
            outer.pack_end(&rm_b, false, false, 0);
            let row = gtk::ListBoxRow::new();
            row.add(&outer);
            self.networks_list.add(&row);
        }
        self.networks_list.show_all();
    }

    fn show_pull_dialog(&self, app: &Rc<App>) {
        let dlg = gtk::Dialog::with_buttons(
            Some(&app.t("dk-pull-title")),
            Some(&app.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Pull", gtk::ResponseType::Accept),
            ],
        );
        dlg.set_default_size(420, 120);
        let content = dlg.content_area();
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.set_margin_start(14);
        content.set_margin_end(14);
        content.set_spacing(8);

        let lbl = gtk::Label::new(Some(&app.t("dk-pull-prompt")));
        lbl.set_halign(gtk::Align::Start);
        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some("postgres:16-alpine"));
        entry.set_activates_default(true);
        dlg.set_default_response(gtk::ResponseType::Accept);
        content.pack_start(&lbl, false, false, 0);
        content.pack_start(&entry, false, false, 0);
        dlg.show_all();

        let resp = dlg.run();
        let img = entry.text().trim().to_string();
        dlg.hide();
        unsafe {
            dlg.destroy();
        }
        app.window.present();

        if resp == gtk::ResponseType::Accept && !img.is_empty() {
            let cwd = app.state.borrow().workspace_root.clone();
            let spec = self.client().pull_image_command(&img);
            TerminalView::open_command_tab(
                app,
                &cwd,
                &spec.program,
                spec.args,
                spec.env,
                &format!("pull:{img}"),
            );
        }
    }

    fn show_run_container_dialog(&self, app: &Rc<App>, image: &str) {
        let dlg = gtk::Dialog::with_buttons(
            Some(&format!("{} — {image}", app.t("dk-run-title"))),
            Some(&app.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            &[
                ("Cancel", gtk::ResponseType::Cancel),
                ("Run", gtk::ResponseType::Accept),
            ],
        );
        dlg.set_default_size(480, 260);
        let content = dlg.content_area();
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        content.set_margin_start(14);
        content.set_margin_end(14);
        content.set_spacing(8);

        let add_row = |label: &str, placeholder: &str| -> gtk::Entry {
            let lbl = gtk::Label::new(Some(label));
            lbl.set_halign(gtk::Align::Start);
            let e = gtk::Entry::new();
            e.set_placeholder_text(Some(placeholder));
            content.pack_start(&lbl, false, false, 0);
            content.pack_start(&e, false, false, 0);
            e
        };
        let name_e = add_row(&app.t("dk-run-name"), "my-service");
        let ports_e = add_row(&app.t("dk-run-ports"), "8080:80");
        let env_e = add_row(&app.t("dk-run-env"), "POSTGRES_PASSWORD=dev");
        let cmd_e = add_row(&app.t("dk-run-cmd"), "");
        dlg.set_default_response(gtk::ResponseType::Accept);
        dlg.show_all();

        let resp = dlg.run();
        let name = name_e.text().trim().to_string();
        let ports: Vec<String> = ports_e
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let envs: Vec<String> = env_e
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let cmd: Vec<String> = cmd_e.text().split_whitespace().map(String::from).collect();
        dlg.hide();
        unsafe {
            dlg.destroy();
        }
        app.window.present();

        if resp == gtk::ResponseType::Accept {
            let client = self.client();
            let image_s = image.to_string();
            let (tx, rx) = mpsc::channel::<Result<String, String>>();
            thread::spawn(move || {
                let n = if name.is_empty() {
                    None
                } else {
                    Some(name.as_str())
                };
                let res = client
                    .run_container(&image_s, n, &ports, &envs, &cmd, true)
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            let app_rc = Rc::clone(app);
            glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                Ok(res) => {
                    match res {
                        Ok(id) => app_rc.set_status_notice(&format!(
                            "Container started: {}",
                            id.trim().chars().take(12).collect::<String>()
                        )),
                        Err(e) => app_rc.set_status_notice(&format!("docker run failed: {e}")),
                    }
                    app_rc
                        .panels
                        .docker_panel
                        .switch_main_tab(DockerMainTab::Containers);
                    app_rc.panels.docker_panel.refresh_async(&app_rc);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            });
        }
    }

    pub fn connect(&self, app: &Rc<App>) {
        // Runtime switch
        {
            let app_rc = Rc::clone(app);
            self.runtime_combo.connect_changed(move |c| {
                let rt = match c.active_id().as_deref() {
                    Some("desktop") => ContainerRuntime::DockerDesktop,
                    Some("podman") => ContainerRuntime::Podman,
                    Some("colima") => ContainerRuntime::Colima,
                    Some("orbstack") => ContainerRuntime::OrbStack,
                    _ => ContainerRuntime::DockerEngine,
                };
                *app_rc.panels.docker_panel.runtime.borrow_mut() = rt;
                app_rc.panels.docker_panel.refresh_async(&app_rc);
            });
        }

        // Refresh + All + Search
        {
            let app_rc = Rc::clone(app);
            self.refresh_btn
                .connect_clicked(move |_| app_rc.panels.docker_panel.refresh_async(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.all_check
                .connect_toggled(move |_| app_rc.panels.docker_panel.refresh_async(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.search_entry.connect_search_changed(move |_| {
                let p = &app_rc.panels.docker_panel;
                p.rebuild_containers(&app_rc);
                p.rebuild_images(&app_rc);
                p.rebuild_volumes(&app_rc);
                p.rebuild_networks(&app_rc);
            });
        }

        // Periodic auto-refresh (5s when enabled and Docker tab is active)
        {
            let app_rc = Rc::clone(app);
            glib::timeout_add_local(Duration::from_secs(5), move || {
                let p = &app_rc.panels.docker_panel;
                if p.auto_refresh_check.is_active()
                    && app_rc.bottom_tool.get() == super::BottomTool::Docker
                    && app_rc.chrome.bottom_panel.is_visible()
                {
                    p.refresh_async(&app_rc);
                }
                glib::ControlFlow::Continue
            });
        }

        // Main tabs
        for (btn, tab) in [
            (&self.tab_containers_btn, DockerMainTab::Containers),
            (&self.tab_compose_btn, DockerMainTab::Compose),
            (&self.tab_images_btn, DockerMainTab::Images),
            (&self.tab_volumes_btn, DockerMainTab::Volumes),
            (&self.tab_networks_btn, DockerMainTab::Networks),
        ] {
            let app_rc = Rc::clone(app);
            btn.connect_clicked(move |_| app_rc.panels.docker_panel.switch_main_tab(tab));
        }

        // Container selection
        {
            let app_rc = Rc::clone(app);
            self.containers_list.connect_row_selected(move |_, row| {
                if let Some(r) = row {
                    let cid = r.widget_name().to_string();
                    if !cid.is_empty() {
                        app_rc.panels.docker_panel.select_container(&app_rc, cid);
                    }
                }
            });
        }

        // Container detail quick buttons
        for (btn, act) in [
            (&self.detail_start_btn, "start"),
            (&self.detail_stop_btn, "stop"),
            (&self.detail_restart_btn, "restart"),
        ] {
            let app_rc = Rc::clone(app);
            btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    app_rc
                        .panels
                        .docker_panel
                        .run_container_action(&app_rc, act, c.id);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.detail_shell_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let name = c.names.first().cloned().unwrap_or(c.short_id);
                    app_rc
                        .panels
                        .docker_panel
                        .open_container_shell(&app_rc, &c.id, &name, "auto");
                }
            });
        }

        // Inspector sub-tabs
        for (btn, tab) in [
            (&self.insp_logs_btn, InspectorTab::Logs),
            (&self.insp_exec_btn, InspectorTab::Exec),
            (&self.insp_files_btn, InspectorTab::Files),
            (&self.insp_inspect_btn, InspectorTab::Inspect),
            (&self.insp_stats_btn, InspectorTab::Stats),
        ] {
            let app_rc = Rc::clone(app);
            btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .docker_panel
                    .switch_inspector_tab(&app_rc, tab)
            });
        }

        // Logs controls
        {
            let app_rc = Rc::clone(app);
            self.logs_follow_check.connect_toggled(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    app_rc.panels.docker_panel.start_logs_loader(&app_rc, &c.id);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.logs_ts_check.connect_toggled(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    app_rc.panels.docker_panel.start_logs_loader(&app_rc, &c.id);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.logs_tail_combo.connect_changed(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    app_rc.panels.docker_panel.start_logs_loader(&app_rc, &c.id);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.logs_filter_entry
                .connect_search_changed(move |_| app_rc.panels.docker_panel.refilter_logs_view());
        }
        {
            let app_rc = Rc::clone(app);
            self.logs_clear_btn.connect_clicked(move |_| {
                app_rc
                    .panels
                    .docker_panel
                    .raw_logs_lines
                    .borrow_mut()
                    .clear();
                if let Some(buf) = app_rc.panels.docker_panel.logs_view.buffer() {
                    buf.set_text("");
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.logs_term_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let name = c.names.first().cloned().unwrap_or(c.short_id);
                    let spec = app_rc
                        .panels
                        .docker_panel
                        .client()
                        .logs_command_with_options(
                            &c.id,
                            true,
                            app_rc.panels.docker_panel.logs_ts_check.is_active(),
                            Some(200),
                        );
                    let cwd = app_rc.state.borrow().workspace_root.clone();
                    TerminalView::open_command_tab(
                        &app_rc,
                        &cwd,
                        &spec.program,
                        spec.args,
                        spec.env,
                        &format!("logs:{name}"),
                    );
                }
            });
        }

        // Exec / Shell controls
        {
            let app_rc = Rc::clone(app);
            self.exec_bash_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let name = c.names.first().cloned().unwrap_or(c.short_id);
                    app_rc
                        .panels
                        .docker_panel
                        .open_container_shell(&app_rc, &c.id, &name, "auto");
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.exec_sh_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let name = c.names.first().cloned().unwrap_or(c.short_id);
                    app_rc
                        .panels
                        .docker_panel
                        .open_container_shell(&app_rc, &c.id, &name, "/bin/sh");
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.exec_run_btn
                .connect_clicked(move |_| app_rc.panels.docker_panel.run_one_shot_exec(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.exec_cmd_entry
                .connect_activate(move |_| app_rc.panels.docker_panel.run_one_shot_exec(&app_rc));
        }
        {
            let app_rc = Rc::clone(app);
            self.exec_clear_btn.connect_clicked(move |_| {
                if let Some(buf) = app_rc.panels.docker_panel.exec_output_view.buffer() {
                    buf.set_text("");
                }
            });
        }

        // Files browser controls
        {
            let app_rc = Rc::clone(app);
            self.files_open_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let p = app_rc
                        .panels
                        .docker_panel
                        .files_path_entry
                        .text()
                        .to_string();
                    app_rc
                        .panels
                        .docker_panel
                        .load_container_files(&app_rc, &c.id, &p);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.files_path_entry.connect_activate(move |e| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let p = e.text().to_string();
                    app_rc
                        .panels
                        .docker_panel
                        .load_container_files(&app_rc, &c.id, &p);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.files_up_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    let cur = app_rc
                        .panels
                        .docker_panel
                        .files_path_entry
                        .text()
                        .to_string();
                    let trimmed = cur.trim_end_matches('/');
                    let parent = match trimmed.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(i) => trimmed[..i].to_string(),
                    };
                    app_rc
                        .panels
                        .docker_panel
                        .files_path_entry
                        .set_text(&parent);
                    app_rc
                        .panels
                        .docker_panel
                        .load_container_files(&app_rc, &c.id, &parent);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.files_list.connect_row_activated(move |_, row| {
                let Ok(idx) = row.widget_name().parse::<usize>() else {
                    return;
                };
                let entry = app_rc
                    .panels
                    .docker_panel
                    .files_entries
                    .borrow()
                    .get(idx)
                    .cloned();
                let Some(e) = entry else { return };
                let Some(c) = app_rc.panels.docker_panel.selected_container() else {
                    return;
                };
                if e.is_dir {
                    app_rc
                        .panels
                        .docker_panel
                        .files_path_entry
                        .set_text(&e.path);
                    app_rc
                        .panels
                        .docker_panel
                        .load_container_files(&app_rc, &c.id, &e.path);
                } else {
                    app_rc
                        .panels
                        .docker_panel
                        .preview_container_file(&app_rc, &c.id, &e.path);
                }
            });
        }

        // Inspect & Stats controls
        {
            let app_rc = Rc::clone(app);
            self.inspect_filter_entry.connect_search_changed(move |_| {
                app_rc.panels.docker_panel.refilter_inspect_view()
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.inspect_refresh_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    app_rc
                        .panels
                        .docker_panel
                        .load_container_inspect(&app_rc, &c.id);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.stats_refresh_btn.connect_clicked(move |_| {
                if let Some(c) = app_rc.panels.docker_panel.selected_container() {
                    app_rc
                        .panels
                        .docker_panel
                        .load_container_stats(&app_rc, &c.id);
                }
            });
        }

        // Compose stack buttons
        for (btn, op) in [
            (&self.compose_up_btn, "up"),
            (&self.compose_build_up_btn, "build-up"),
            (&self.compose_restart_btn, "restart"),
            (&self.compose_down_btn, "down"),
        ] {
            let app_rc = Rc::clone(app);
            btn.connect_clicked(move |_| {
                let root = app_rc.state.borrow().workspace_root.clone();
                if let Some(abs) = glcode_docker::discover_compose_files(&root)
                    .into_iter()
                    .next()
                {
                    let rel = abs
                        .strip_prefix(&root)
                        .map(|r| r.to_string_lossy().into_owned())
                        .unwrap_or_else(|_| abs.to_string_lossy().into_owned());
                    app_rc
                        .panels
                        .docker_panel
                        .run_compose_op(&app_rc, &rel, op, None);
                }
            });
        }
        {
            let app_rc = Rc::clone(app);
            self.compose_logs_btn.connect_clicked(move |_| {
                let cwd = app_rc.state.borrow().workspace_root.clone();
                if let Some(abs) = glcode_docker::discover_compose_files(&cwd)
                    .into_iter()
                    .next()
                {
                    let spec = app_rc.panels.docker_panel.client().compose_logs_command(
                        abs.to_str(),
                        None,
                        true,
                        Some(200),
                    );
                    TerminalView::open_command_tab(
                        &app_rc,
                        &cwd,
                        &spec.program,
                        spec.args,
                        spec.env,
                        "compose:logs",
                    );
                }
            });
        }

        // Images pull
        {
            let app_rc = Rc::clone(app);
            self.images_pull_btn
                .connect_clicked(move |_| app_rc.panels.docker_panel.show_pull_dialog(&app_rc));
        }
    }
}

fn format_ports(c: &ContainerInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    for p in &c.ports {
        let s = match p.public_port {
            Some(pub_p) => format!("{pub_p}→{}/{}", p.private_port, p.protocol),
            None => format!("{}/{}", p.private_port, p.protocol),
        };
        if !parts.contains(&s) {
            parts.push(s);
        }
    }
    parts.join(", ")
}
