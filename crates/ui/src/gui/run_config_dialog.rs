//! JetBrains-style Run/Debug & Build Configurations dialog, toolbar dropdown popover,
//! and asynchronous streaming process runner with Stop support.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use glcode_core::run_config::{
    builtin_run_templates, discover_go_main_packages, flatten_execution_plan, format_env_entries,
    generate_unique_config_id, parse_env_entries, template_label, ResolvedInvocation,
    RunConfiguration,
};
use glcode_core::security::mask_secrets;
use glcode_core::state::ProjectTrustState;
use gtk::prelude::*;

use super::assets::icon_image;
use super::style::add_class;
use super::{panels, App, BottomTool};
use crate::icons::IconId;

thread_local! {
    static ACTIVE_ADD_MENU: RefCell<Option<gtk::Menu>> = const { RefCell::new(None) };
}

// ----------------------------------------------------------------------------------------
// Async streaming Run / Build process runner
// ----------------------------------------------------------------------------------------

enum RunStreamEvent {
    Line(String),
    StepFinished {
        name: String,
        code: i32,
        elapsed_ms: u64,
    },
    AllDone {
        name: String,
        exit_code: i32,
        total_ms: u64,
        stopped: bool,
    },
}

pub(crate) struct RunProcessState {
    running: Cell<bool>,
    current_name: RefCell<String>,
    stop_flag: RefCell<Option<Arc<AtomicBool>>>,
    active_child: RefCell<Option<Arc<Mutex<Option<Child>>>>>,
    /// Incremented on every launch. Events of an older run (still draining after a Rerun)
    /// must not touch the state or the output of the current one.
    generation: Cell<u64>,
}

impl Default for RunProcessState {
    fn default() -> Self {
        Self {
            running: Cell::new(false),
            current_name: RefCell::new(String::new()),
            stop_flag: RefCell::new(None),
            active_child: RefCell::new(None),
            generation: Cell::new(0),
        }
    }
}

impl RunProcessState {
    pub fn is_running(&self) -> bool {
        self.running.get()
    }

    pub fn stop(&self) -> Option<String> {
        if !self.running.get() {
            return None;
        }
        if let Some(flag) = self.stop_flag.borrow().as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
        // Take the child out and stop its whole process group off the UI thread (SIGTERM,
        // then SIGKILL after a grace period): wrappers like `npm run dev` or `sudo -E prog`
        // start grandchildren that a plain kill() of the direct child would leave running.
        if let Some(child_arc) = self.active_child.borrow().as_ref() {
            let taken = child_arc.lock().ok().and_then(|mut g| g.take());
            if let Some(mut child) = taken {
                let _ = thread::Builder::new()
                    .name("glcode-run-stop".into())
                    .spawn(move || {
                        glcode_common::process::terminate_tree(&mut child, Duration::from_secs(2));
                    });
            }
        }
        Some(self.current_name.borrow().clone())
    }
}

/// Launches `cfg` asynchronously with live stdout/stderr streaming into the Run tool window,
/// or in the embedded PTY terminal when `cfg.open_in_terminal` is checked.
pub(crate) fn launch_configuration(app: &Rc<App>, cfg: RunConfiguration) {
    if app.state.borrow().trust_state != ProjectTrustState::Trusted {
        let msg = app.t("trust-banner");
        {
            let mut wb = app.state.borrow_mut();
            wb.last_run_output = format!("Blocked: {msg}");
            wb.status_message = msg;
        }
        app.banner_dismissed.set(false);
        app.chrome.banner.set_reveal_child(true);
        panels::refresh_run(app);
        app.show_bottom(BottomTool::Run, false);
        app.refresh_status();
        return;
    }

    if app.state.borrow().settings.editor.auto_save_ms > 0 {
        app.auto_save_dirty_tabs();
    }

    let (workspace_root, all_configs) = {
        let mut wb = app.state.borrow_mut();
        wb.active_run_config_id = Some(cfg.id.clone());
        (wb.workspace_root.clone(), wb.all_run_configurations())
    };
    app.refresh_header();

    let plan = flatten_execution_plan(&cfg, &all_configs);
    if plan.is_empty() {
        app.state.borrow_mut().last_run_output =
            format!("Configuration '{}' has no executable steps.", cfg.name);
        panels::refresh_run(app);
        app.show_bottom(BottomTool::Run, false);
        return;
    }

    let all_steps: Vec<ResolvedInvocation> = plan
        .iter()
        .flat_map(|c| c.resolve_steps(&workspace_root))
        .collect();
    if all_steps.is_empty() {
        app.state.borrow_mut().last_run_output =
            format!("Configuration '{}' has no executable steps.", cfg.name);
        panels::refresh_run(app);
        app.show_bottom(BottomTool::Run, false);
        return;
    }

    let any_sudo = all_steps.iter().any(|s| s.needs_sudo);
    // `run_with_sudo` can come from a shared `.glcode/run/*.toml` or an imported `.idea`
    // configuration: never escalate to root without an explicit confirmation.
    if any_sudo {
        let cmds = all_steps
            .iter()
            .filter(|s| s.needs_sudo)
            .map(|s| s.display_command.clone())
            .collect::<Vec<_>>()
            .join("; ");
        let title = app.t_args("rc-sudo-confirm-title", &[("name", &cfg.name)]);
        let detail = app.t_args("rc-sudo-confirm-detail", &[("cmd", &cmds)]);
        if !crate::gui::git_dialogs::confirm_git(
            app,
            &title,
            &detail,
            &app.t("rc-sudo-confirm-btn"),
            true,
        ) {
            return;
        }
    }
    let sudo_needs_tty = any_sudo
        && !Command::new("sudo")
            .args(["-n", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());

    if cfg.open_in_terminal || sudo_needs_tty {
        // Ensure any explicit output parent directory exists before chaining commands in terminal.
        for inv in &all_steps {
            if inv.program == "go" {
                if let Some(pos) = inv.args.iter().position(|a| a == "-o") {
                    if let Some(out_p) = inv.args.get(pos + 1) {
                        if let Some(parent) = std::path::Path::new(out_p).parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                    }
                }
            }
        }
        let cmd_line = match glcode_core::run_config::write_terminal_script(&all_steps) {
            Ok(line) => format!("{line}\n"),
            Err(e) => {
                let msg = format!("{}: {e}", cfg.name);
                app.state.borrow_mut().status_message = msg;
                app.refresh_status();
                return;
            }
        };
        app.show_bottom(BottomTool::Terminal, true);
        app.terminal.write(cmd_line.as_bytes());
        let msg = app
            .state
            .borrow()
            .l10n
            .t_args("rc-running", &[("name", &cfg.name)]);
        app.state.borrow_mut().status_message = msg;
        app.refresh_status();
        return;
    }

    // Stop any previous running process unless parallel instances are allowed.
    if app.run_proc.is_running() && !cfg.allow_parallel {
        let _ = app.run_proc.stop();
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let child_holder: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
    let generation = app.run_proc.generation.get().wrapping_add(1);
    app.run_proc.generation.set(generation);
    app.run_proc.running.set(true);
    *app.run_proc.current_name.borrow_mut() = cfg.name.clone();
    *app.run_proc.stop_flag.borrow_mut() = Some(Arc::clone(&stop_flag));
    *app.run_proc.active_child.borrow_mut() = Some(Arc::clone(&child_holder));
    app.sync_run_controls();

    let header_cmd = cfg.command_preview();
    {
        let mut wb = app.state.borrow_mut();
        wb.last_run_output = format!("$ {}\n", mask_secrets(&header_cmd));
        wb.status_message = wb.l10n.t_args("rc-running", &[("name", &cfg.name)]);
    }
    panels::refresh_run(app);
    app.show_bottom(BottomTool::Run, false);
    app.refresh_status();

    let (tx, rx) = mpsc::channel::<RunStreamEvent>();
    let cfg_name = cfg.name.clone();

    let _ = thread::Builder::new()
        .name("glcode-run-exec".into())
        .spawn(move || {
            let total_t0 = Instant::now();
            let mut last_code = 0i32;

            for inv in all_steps {
                if stop_flag.load(Ordering::SeqCst) {
                    if let Some(ref tmp) = inv.cleanup_file {
                        let _ = std::fs::remove_file(tmp);
                    }
                    break;
                }
                if inv.program.is_empty() {
                    let _ = tx.send(RunStreamEvent::Line(format!(
                        "error: step '{}' has an empty program",
                        inv.step_label
                    )));
                    last_code = -1;
                    break;
                }
                // Ensure output parent dir exists for `go build -o ...`
                if inv.program == "go" {
                    if let Some(pos) = inv.args.iter().position(|a| a == "-o") {
                        if let Some(out_p) = inv.args.get(pos + 1) {
                            if let Some(parent) = std::path::Path::new(out_p).parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                        }
                    }
                }
                let _ = tx.send(RunStreamEvent::Line(format!(
                    "=== {} ({}) ===",
                    inv.step_label,
                    mask_secrets(&inv.display_command)
                )));

                let step_t0 = Instant::now();
                let mut cmd = if inv.needs_sudo {
                    let mut c = Command::new("sudo");
                    c.arg("-E").arg(&inv.program).args(&inv.args);
                    c
                } else {
                    let mut c = Command::new(&inv.program);
                    c.args(&inv.args);
                    c
                };
                cmd.current_dir(&inv.working_dir)
                    .envs(&inv.env)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                glcode_common::process::spawn_in_new_group(&mut cmd);

                match cmd.spawn() {
                    Ok(mut child) => {
                        let stdout = child.stdout.take();
                        let stderr = child.stderr.take();
                        if let Ok(mut guard) = child_holder.lock() {
                            *guard = Some(child);
                        }

                        let tx_out = tx.clone();
                        let out_handle = stdout.map(|s| {
                            thread::spawn(move || {
                                for line in BufReader::new(s).lines().map_while(Result::ok) {
                                    if tx_out
                                        .send(RunStreamEvent::Line(mask_secrets(&line)))
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            })
                        });

                        let tx_err = tx.clone();
                        let err_handle = stderr.map(|s| {
                            thread::spawn(move || {
                                for line in BufReader::new(s).lines().map_while(Result::ok) {
                                    if tx_err
                                        .send(RunStreamEvent::Line(mask_secrets(&line)))
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            })
                        });

                        // Poll wait() with small sleeps so stop() can take the mutex and kill() immediately.
                        let exit_code = loop {
                            let done = {
                                if let Ok(mut guard) = child_holder.lock() {
                                    if let Some(ch) = guard.as_mut() {
                                        match ch.try_wait() {
                                            Ok(Some(st)) => Some(st.code().unwrap_or(-1)),
                                            Ok(None) => None,
                                            Err(_) => Some(-1),
                                        }
                                    } else {
                                        Some(-1)
                                    }
                                } else {
                                    Some(-1)
                                }
                            };
                            if let Some(code) = done {
                                if let Ok(mut guard) = child_holder.lock() {
                                    *guard = None;
                                }
                                break code;
                            }
                            thread::sleep(Duration::from_millis(25));
                        };

                        // After a Stop, a surviving process may still hold the pipes open: do not
                        // block on the readers then (they end when the pipe closes).
                        if !stop_flag.load(Ordering::SeqCst) {
                            if let Some(h) = out_handle {
                                let _ = h.join();
                            }
                            if let Some(h) = err_handle {
                                let _ = h.join();
                            }
                        }
                        if let Some(ref tmp) = inv.cleanup_file {
                            let _ = std::fs::remove_file(tmp);
                        }

                        last_code = exit_code;
                        let step_ms = step_t0.elapsed().as_millis() as u64;
                        let _ = tx.send(RunStreamEvent::StepFinished {
                            name: inv.step_label,
                            code: exit_code,
                            elapsed_ms: step_ms,
                        });
                        if exit_code != 0 {
                            break;
                        }
                    }
                    Err(err) => {
                        if let Some(ref tmp) = inv.cleanup_file {
                            let _ = std::fs::remove_file(tmp);
                        }
                        let _ = tx.send(RunStreamEvent::Line(format!(
                            "error: failed to start `{}`: {err}",
                            inv.program
                        )));
                        last_code = -1;
                        break;
                    }
                }
            }

            let stopped = stop_flag.load(Ordering::SeqCst);
            let _ = tx.send(RunStreamEvent::AllDone {
                name: cfg_name,
                exit_code: last_code,
                total_ms: total_t0.elapsed().as_millis() as u64,
                stopped,
            });
        });

    let app_c = Rc::clone(app);
    glib::timeout_add_local(Duration::from_millis(40), move || {
        let mut dirty = false;
        let mut finished = false;
        // A newer launch replaced this run: keep draining (so the worker can finish) but drop
        // its output and never reset the newer run's state.
        let current = app_c.run_proc.generation.get() == generation;

        loop {
            let ev = match rx.try_recv() {
                Ok(ev) => ev,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // The worker died without AllDone (e.g. it panicked).
                    if current {
                        app_c.run_proc.running.set(false);
                        *app_c.run_proc.stop_flag.borrow_mut() = None;
                        *app_c.run_proc.active_child.borrow_mut() = None;
                    }
                    finished = true;
                    break;
                }
            };
            if !current {
                if matches!(ev, RunStreamEvent::AllDone { .. }) {
                    finished = true;
                }
                continue;
            }
            match ev {
                RunStreamEvent::Line(line) => {
                    let mut wb = app_c.state.borrow_mut();
                    wb.append_run_output(&line);
                    dirty = true;
                }
                RunStreamEvent::StepFinished {
                    name,
                    code,
                    elapsed_ms,
                } => {
                    let mut wb = app_c.state.borrow_mut();
                    wb.append_run_output(&format!("[exit {code} in {elapsed_ms} ms — {name}]"));
                    dirty = true;
                }
                RunStreamEvent::AllDone {
                    name,
                    exit_code,
                    total_ms,
                    stopped,
                } => {
                    app_c.run_proc.running.set(false);
                    *app_c.run_proc.stop_flag.borrow_mut() = None;
                    *app_c.run_proc.active_child.borrow_mut() = None;
                    {
                        let mut wb = app_c.state.borrow_mut();
                        if stopped {
                            wb.append_run_output("[Stopped by user]");
                            wb.status_message = wb.l10n.t_args("rc-stopped", &[("name", &name)]);
                        } else if exit_code == 0 {
                            wb.status_message = wb.l10n.t_args(
                                "rc-finished-ok",
                                &[("name", &name), ("ms", &total_ms.to_string())],
                            );
                        } else {
                            wb.status_message = wb.l10n.t_args(
                                "rc-finished-fail",
                                &[
                                    ("name", &name),
                                    ("code", &exit_code.to_string()),
                                    ("ms", &total_ms.to_string()),
                                ],
                            );
                        }
                    }
                    dirty = true;
                    finished = true;
                }
            }
        }

        if dirty {
            panels::refresh_run(&app_c);
            let adj = app_c.panels.run_page.vadjustment();
            let target = (adj.upper() - adj.page_size()).max(adj.lower());
            adj.set_value(target);
        }
        if finished {
            if current {
                app_c.sync_run_controls();
                app_c.refresh_status();
                app_c.editor.canvas.queue_draw();
            }
            return glib::ControlFlow::Break;
        }
        glib::ControlFlow::Continue
    });
}

// ----------------------------------------------------------------------------------------
// JetBrains-style "Run/Debug & Build Configurations" Modal Dialog
// ----------------------------------------------------------------------------------------

const TCOL_MARKUP: u32 = 0;
const TCOL_ID: u32 = 1;
const TCOL_IS_HEADER: u32 = 2;

struct DialogModel {
    configs: Vec<RunConfiguration>,
    deleted_ids: Vec<String>,
    selected_id: Option<String>,
    workspace_root: PathBuf,
    npm_scripts: Vec<String>,
    go_main_packages: Vec<(String, String)>,
}

/// Prevents GTK3 `ComboBoxText` inside a `ScrolledWindow` from silently changing its selected
/// item (e.g. accidentally flipping `GOOS` to `windows`) when scrolling the form with the wheel.
fn disable_combo_scroll(combo: &gtk::ComboBoxText) {
    combo.connect_scroll_event(|c, _| {
        c.stop_signal_emission_by_name("scroll-event");
        glib::Propagation::Proceed
    });
}

fn split_shell_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in raw.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        match (quote, ch) {
            (None, '\\') => escape = true,
            (None, '\'' | '"') => quote = Some(ch),
            (Some(q), c) if c == q => quote = None,
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn form_label(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_halign(gtk::Align::End);
    l.set_xalign(1.0);
    add_class(&l, "glc-muted");
    l
}

fn pick_dir_or_file(parent: &gtk::Dialog, folder: bool, start: &PathBuf) -> Option<String> {
    let action = if folder {
        gtk::FileChooserAction::SelectFolder
    } else {
        gtk::FileChooserAction::Open
    };
    let dlg = gtk::FileChooserDialog::with_buttons(
        Some(if folder {
            "Select Directory"
        } else {
            "Select File"
        }),
        Some(parent),
        action,
        &[
            ("Cancel", gtk::ResponseType::Cancel),
            ("Select", gtk::ResponseType::Accept),
        ],
    );
    let _ = dlg.set_current_folder(start);
    let resp = dlg.run();
    let chosen = if resp == gtk::ResponseType::Accept {
        dlg.filename().map(|p| {
            p.strip_prefix(start)
                .map(|rel| {
                    let s = rel.to_string_lossy().to_string();
                    if s.is_empty() {
                        ".".into()
                    } else {
                        s
                    }
                })
                .unwrap_or_else(|_| p.display().to_string())
        })
    } else {
        None
    };
    dlg.hide();
    unsafe {
        dlg.destroy();
    }
    chosen
}

/// Opens the full JetBrains-style "Run/Debug & Build Configurations" editor dialog.
pub(crate) fn show_run_config_dialog(app: &Rc<App>, initial_select_id: Option<&str>) {
    let (l10n, workspace_root, saved, auto_cfgs, npm_scripts, default_sel) = {
        let wb = app.state.borrow();
        let npm_scripts: Vec<String> = wb
            .detection
            .scripts
            .iter()
            .filter(|s| s.source == "package.json")
            .filter_map(|s| s.command.get(2).cloned())
            .collect();
        let default_sel = initial_select_id
            .map(str::to_string)
            .or_else(|| wb.active_run_config_id.clone())
            .or_else(|| wb.run_configs.first().map(|c| c.id.clone()))
            .or_else(|| wb.auto_run_configs.first().map(|c| c.id.clone()));
        (
            wb.l10n.clone(),
            wb.workspace_root.clone(),
            wb.run_configs.clone(),
            wb.auto_run_configs.clone(),
            npm_scripts,
            default_sel,
        )
    };
    let t = |k: &str| l10n.t(k);

    // Combine saved configs + auto-detected configs (marking auto configs cleanly so user can customize & save them).
    let mut initial_list = saved;
    for ac in auto_cfgs {
        if !initial_list.iter().any(|c| c.id == ac.id) {
            initial_list.push(ac);
        }
    }

    let (_, go_main_packages) = discover_go_main_packages(&workspace_root);
    let model = Rc::new(RefCell::new(DialogModel {
        configs: initial_list,
        deleted_ids: Vec::new(),
        selected_id: default_sel,
        workspace_root: workspace_root.clone(),
        npm_scripts,
        go_main_packages,
    }));

    let dialog = gtk::Dialog::with_buttons(
        Some(&t("rc-title")),
        Some(&app.window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dialog.set_default_size(960, 640);

    let btn_cancel = dialog.add_button(&t("ui-cancel"), gtk::ResponseType::Cancel);
    let btn_apply = gtk::Button::with_label(&t("rc-apply"));
    add_class(&btn_apply, "glc-outline");
    dialog.add_action_widget(&btn_apply, gtk::ResponseType::Other(1));
    let btn_ok = dialog.add_button(&t("ui-ok"), gtk::ResponseType::Ok);
    add_class(&btn_ok, "suggested-action");
    let btn_run = dialog.add_button(&t("action-run"), gtk::ResponseType::Apply);
    add_class(&btn_run, "glc-accent");
    let _ = btn_cancel;

    let content = dialog.content_area();
    content.set_spacing(0);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_position(295);
    content.pack_start(&paned, true, true, 0);

    // ---- Left pane: toolbar + categorized configuration tree ----
    let left_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    add_class(&left_box, "glc-rc-sidebar");
    left_box.set_size_request(260, -1);

    let scale = app.window.scale_factor();
    let accent_hex = app.state.borrow().theme.ui.accent.clone();
    let muted_hex = app.state.borrow().theme.ui.text_muted.clone();
    let err_hex = app.state.borrow().theme.ui.error.clone();

    let left_bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    add_class(&left_bar, "glc-rc-toolbar");

    let add_btn = gtk::Button::new();
    add_class(&add_btn, "glc-icon");
    add_btn.set_relief(gtk::ReliefStyle::None);
    add_btn.add(&icon_image(IconId::Plus, &accent_hex, 15, scale));
    add_btn.set_tooltip_text(Some(&t("rc-add")));

    let del_btn = gtk::Button::new();
    add_class(&del_btn, "glc-icon");
    del_btn.set_relief(gtk::ReliefStyle::None);
    del_btn.add(&icon_image(IconId::Minus, &err_hex, 15, scale));
    del_btn.set_tooltip_text(Some(&t("rc-remove")));

    let dup_btn = gtk::Button::new();
    add_class(&dup_btn, "glc-icon");
    dup_btn.set_relief(gtk::ReliefStyle::None);
    dup_btn.add(&icon_image(IconId::Copy, &muted_hex, 14, scale));
    dup_btn.set_tooltip_text(Some(&t("rc-duplicate")));

    let detect_btn = gtk::Button::with_label(&t("rc-auto-detect"));
    add_class(&detect_btn, "glc-small");
    detect_btn.set_relief(gtk::ReliefStyle::None);

    let idea_btn = gtk::Button::with_label(&t("rc-import-idea"));
    add_class(&idea_btn, "glc-small");
    idea_btn.set_relief(gtk::ReliefStyle::None);

    left_bar.pack_start(&add_btn, false, false, 0);
    left_bar.pack_start(&del_btn, false, false, 0);
    left_bar.pack_start(&dup_btn, false, false, 0);
    left_bar.pack_end(&idea_btn, false, false, 0);
    left_bar.pack_end(&detect_btn, false, false, 0);
    left_box.pack_start(&left_bar, false, false, 0);

    let tree_store = gtk::TreeStore::new(&[
        String::static_type(),
        String::static_type(),
        bool::static_type(),
    ]);
    let tree_view = gtk::TreeView::with_model(&tree_store);
    tree_view.set_headers_visible(false);
    tree_view.set_show_expanders(true);
    let tcol = gtk::TreeViewColumn::new();
    let tcell = gtk::CellRendererText::new();
    tcell.set_padding(6, 4);
    tcell.set_property("ellipsize", pango::EllipsizeMode::End);
    TreeViewColumnExt::pack_start(&tcol, &tcell, true);
    TreeViewColumnExt::add_attribute(&tcol, &tcell, "markup", TCOL_MARKUP as i32);
    tree_view.append_column(&tcol);

    let tree_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    tree_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    tree_scroll.add(&tree_view);
    left_box.pack_start(&tree_scroll, true, true, 0);
    paned.pack1(&left_box, false, false);

    // ---- Right pane: scrollable configuration form + pinned live Command Preview ----
    let right_pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let right_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let right_scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    right_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    right_scroll.add(&right_container);
    right_pane.pack_start(&right_scroll, true, true, 0);

    let pinned_preview_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    pinned_preview_box.set_margin_start(14);
    pinned_preview_box.set_margin_end(14);
    pinned_preview_box.set_margin_top(6);
    pinned_preview_box.set_margin_bottom(8);
    let pinned_prev_title = gtk::Label::new(Some(&t("rc-command-preview").to_uppercase()));
    add_class(&pinned_prev_title, "glc-section-title");
    pinned_prev_title.set_halign(gtk::Align::Start);
    let pinned_preview_lbl = gtk::Label::new(None);
    add_class(&pinned_preview_lbl, "glc-rc-preview");
    pinned_preview_lbl.set_halign(gtk::Align::Fill);
    pinned_preview_lbl.set_xalign(0.0);
    pinned_preview_lbl.set_selectable(true);
    pinned_preview_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
    pinned_preview_box.pack_start(&pinned_prev_title, false, false, 0);
    pinned_preview_box.pack_start(&pinned_preview_lbl, false, false, 0);
    right_pane.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        0,
    );
    right_pane.pack_start(&pinned_preview_box, false, false, 0);

    paned.pack2(&right_pane, true, false);

    let syncing_tree = Rc::new(Cell::new(false));
    let l10n_rc = Rc::new(l10n);

    type CbHolder = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_tree_holder: CbHolder = Rc::new(RefCell::new(None));
    let rebuild_editor_holder: CbHolder = Rc::new(RefCell::new(None));

    // ---- Rebuild left tree grouped by configuration type ----
    let rebuild_tree: Rc<dyn Fn()> = {
        let model = Rc::clone(&model);
        let tree_store = tree_store.clone();
        let tree_view = tree_view.clone();
        let syncing = Rc::clone(&syncing_tree);
        let muted = muted_hex.clone();
        let accent = accent_hex.clone();
        Rc::new(move || {
            syncing.set(true);
            tree_store.clear();
            let m = model.borrow();

            let mut groups: BTreeMap<String, Vec<&RunConfiguration>> = BTreeMap::new();
            for c in &m.configs {
                let grp = template_label(&c.kind).to_string();
                groups.entry(grp).or_default().push(c);
            }

            let mut selected_path: Option<gtk::TreePath> = None;
            for (group_name, items) in groups {
                let header_markup = format!(
                    "<b>{}</b>  <span foreground='{muted}' size='small'>({})</span>",
                    glib::markup_escape_text(&group_name),
                    items.len()
                );
                let parent_iter = tree_store.insert_with_values(
                    None,
                    None,
                    &[
                        (TCOL_MARKUP, &header_markup),
                        (TCOL_ID, &String::new()),
                        (TCOL_IS_HEADER, &true),
                    ],
                );
                for cfg in items {
                    let badge = if cfg.is_build_target {
                        format!("<span foreground='{accent}' size='small'>[BUILD]</span> ")
                    } else if cfg.kind == "compound" {
                        format!("<span foreground='{accent}' size='small'>[MULTI]</span> ")
                    } else {
                        String::new()
                    };
                    let markup = format!("{badge}{}", glib::markup_escape_text(&cfg.name));
                    let it = tree_store.insert_with_values(
                        Some(&parent_iter),
                        None,
                        &[
                            (TCOL_MARKUP, &markup),
                            (TCOL_ID, &cfg.id),
                            (TCOL_IS_HEADER, &false),
                        ],
                    );
                    if m.selected_id.as_deref() == Some(cfg.id.as_str()) {
                        selected_path = tree_store.path(&it);
                    }
                }
            }

            tree_view.expand_all();
            if let Some(path) = selected_path {
                tree_view.selection().select_path(&path);
                tree_view.scroll_to_cell(
                    Some(&path),
                    None::<&gtk::TreeViewColumn>,
                    false,
                    0.0,
                    0.0,
                );
            }
            syncing.set(false);
        })
    };
    *rebuild_tree_holder.borrow_mut() = Some(Rc::clone(&rebuild_tree));

    // ---- Rebuild right editor panel for the selected configuration ----
    let rebuild_editor: Rc<dyn Fn()> = {
        let model = Rc::clone(&model);
        let container = right_container.clone();
        let preview_lbl = pinned_preview_lbl.clone();
        let dialog_c = dialog.clone();
        let l10n = Rc::clone(&l10n_rc);
        let tree_holder = Rc::clone(&rebuild_tree_holder);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        Rc::new(move || {
            for child in container.children() {
                container.remove(&child);
            }

            let selected_id = model.borrow().selected_id.clone();
            let Some(sel_id) = selected_id else {
                preview_lbl.set_text("");
                preview_lbl.set_tooltip_text(None);
                let empty = gtk::Label::new(Some(&l10n.t("rc-select-hint")));
                add_class(&empty, "glc-empty");
                empty.set_line_wrap(true);
                empty.set_margin_top(60);
                empty.set_margin_start(32);
                empty.set_margin_end(32);
                container.pack_start(&empty, true, true, 0);
                container.show_all();
                return;
            };

            let cfg_snap = match model
                .borrow()
                .configs
                .iter()
                .find(|c| c.id == sel_id)
                .cloned()
            {
                Some(c) => c,
                None => return,
            };

            let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
            body.set_margin_start(18);
            body.set_margin_end(18);
            body.set_margin_top(14);
            body.set_margin_bottom(14);
            container.pack_start(&body, true, true, 0);

            // Update pinned command preview label on every edit.
            let init_preview = cfg_snap.command_preview();
            preview_lbl.set_text(&init_preview);
            preview_lbl.set_tooltip_text(Some(&init_preview));

            let update_preview = {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let preview_lbl = preview_lbl.clone();
                Rc::new(move || {
                    if let Some(c) = model.borrow().configs.iter().find(|c| c.id == sel_id) {
                        let p = c.command_preview();
                        preview_lbl.set_text(&p);
                        preview_lbl.set_tooltip_text(Some(&p));
                    }
                })
            };

            // Helper to mutate selected config + sync options + update preview
            let mutate_cfg = {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let update_preview = Rc::clone(&update_preview);
                Rc::new(move |f: Box<dyn FnOnce(&mut RunConfiguration)>| {
                    {
                        let mut m = model.borrow_mut();
                        if let Some(c) = m.configs.iter_mut().find(|c| c.id == sel_id) {
                            f(c);
                            c.sync_command_from_options();
                        }
                    }
                    update_preview();
                })
            };

            // ---- Top Name + Type + Flags header ----
            let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let name_lbl = form_label(&l10n.t("rc-name"));
            let name_entry = gtk::Entry::new();
            name_entry.set_text(&cfg_snap.name);
            name_entry.set_hexpand(true);
            {
                let model = Rc::clone(&model);
                let sel_id = sel_id.clone();
                let tree_holder = Rc::clone(&tree_holder);
                name_entry.connect_changed(move |e| {
                    let val = e.text().to_string();
                    if let Some(c) = model
                        .borrow_mut()
                        .configs
                        .iter_mut()
                        .find(|c| c.id == sel_id)
                    {
                        c.name = val;
                    }
                    if let Some(cb) = tree_holder.borrow().as_ref().cloned() {
                        cb();
                    }
                });
            }
            let type_pill = gtk::Label::new(Some(template_label(&cfg_snap.kind)));
            add_class(&type_pill, "glc-pill");
            add_class(&type_pill, "glc-accent");
            type_pill.set_valign(gtk::Align::Center);

            top_row.pack_start(&name_lbl, false, false, 0);
            top_row.pack_start(&name_entry, true, true, 0);
            top_row.pack_end(&type_pill, false, false, 0);
            body.pack_start(&top_row, false, false, 0);

            let flags_row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
            let chk_store = gtk::CheckButton::with_label(&l10n.t("rc-store-project"));
            chk_store.set_active(cfg_snap.store_as_project_file);
            {
                let mutate = Rc::clone(&mutate_cfg);
                chk_store.connect_toggled(move |c| {
                    let v = c.is_active();
                    mutate(Box::new(move |cfg| cfg.store_as_project_file = v));
                });
            }
            let chk_parallel = gtk::CheckButton::with_label(&l10n.t("rc-allow-parallel"));
            chk_parallel.set_active(cfg_snap.allow_parallel);
            {
                let mutate = Rc::clone(&mutate_cfg);
                chk_parallel.connect_toggled(move |c| {
                    let v = c.is_active();
                    mutate(Box::new(move |cfg| cfg.allow_parallel = v));
                });
            }
            let chk_term = gtk::CheckButton::with_label(&l10n.t("rc-open-in-terminal"));
            chk_term.set_active(cfg_snap.open_in_terminal);
            {
                let mutate = Rc::clone(&mutate_cfg);
                chk_term.connect_toggled(move |c| {
                    let v = c.is_active();
                    mutate(Box::new(move |cfg| cfg.open_in_terminal = v));
                });
            }
            flags_row.pack_start(&chk_store, false, false, 0);
            flags_row.pack_start(&chk_parallel, false, false, 0);
            if cfg_snap.kind != "compound" {
                flags_row.pack_start(&chk_term, false, false, 0);
            }
            if cfg_snap.kind != "compound" && cfg_snap.kind != "go-build" {
                let chk_sudo_top = gtk::CheckButton::with_label(&l10n.t("rc-run-with-sudo"));
                chk_sudo_top.set_active(cfg_snap.run_with_sudo);
                chk_sudo_top.set_tooltip_text(Some(&l10n.t("rc-run-with-sudo-hint")));
                let mutate = Rc::clone(&mutate_cfg);
                chk_sudo_top.connect_toggled(move |c| {
                    let v = c.is_active();
                    mutate(Box::new(move |cfg| cfg.run_with_sudo = v));
                });
                flags_row.pack_start(&chk_sudo_top, false, false, 0);
            }
            body.pack_start(&flags_row, false, false, 0);
            body.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                2,
            );

            // ---- Template-specific grid ----
            let grid = gtk::Grid::new();
            grid.set_row_spacing(8);
            grid.set_column_spacing(10);
            let mut row_idx = 0i32;

            let add_opt_entry = |grid: &gtk::Grid,
                                 row: &mut i32,
                                 label_txt: &str,
                                 opt_key: &'static str,
                                 placeholder: &str| {
                let lbl = form_label(label_txt);
                let ent = gtk::Entry::new();
                ent.set_hexpand(true);
                ent.set_text(cfg_snap.opt(opt_key));
                if !placeholder.is_empty() {
                    ent.set_placeholder_text(Some(placeholder));
                }
                let mutate = Rc::clone(&mutate_cfg);
                ent.connect_changed(move |e| {
                    let v = e.text().to_string();
                    mutate(Box::new(move |cfg| {
                        cfg.options.insert(opt_key.to_string(), v);
                    }));
                });
                grid.attach(&lbl, 0, *row, 1, 1);
                grid.attach(&ent, 1, *row, 2, 1);
                *row += 1;
            };

            let add_opt_combo = |grid: &gtk::Grid,
                                 row: &mut i32,
                                 label_txt: &str,
                                 opt_key: &'static str,
                                 choices: &[(&str, &str)]| {
                let lbl = form_label(label_txt);
                let combo = gtk::ComboBoxText::new();
                disable_combo_scroll(&combo);
                for &(id, title) in choices {
                    combo.append(Some(id), title);
                }
                let cur = cfg_snap.opt(opt_key);
                if !combo.set_active_id(Some(cur)) {
                    combo.set_active(Some(0));
                }
                let mutate = Rc::clone(&mutate_cfg);
                combo.connect_changed(move |c| {
                    if let Some(id) = c.active_id() {
                        let v = id.to_string();
                        mutate(Box::new(move |cfg| {
                            cfg.options.insert(opt_key.to_string(), v);
                        }));
                    }
                });
                grid.attach(&lbl, 0, *row, 1, 1);
                grid.attach(&combo, 1, *row, 2, 1);
                *row += 1;
            };

            let add_opt_check =
                |grid: &gtk::Grid, row: &mut i32, label_txt: &str, opt_key: &'static str| {
                    let chk = gtk::CheckButton::with_label(label_txt);
                    chk.set_active(cfg_snap.opt_bool(opt_key));
                    let mutate = Rc::clone(&mutate_cfg);
                    chk.connect_toggled(move |c| {
                        let v = if c.is_active() { "true" } else { "false" }.to_string();
                        mutate(Box::new(move |cfg| {
                            cfg.options.insert(opt_key.to_string(), v);
                        }));
                    });
                    grid.attach(&chk, 1, *row, 2, 1);
                    *row += 1;
                };

            match cfg_snap.kind.as_str() {
                "cargo-build" | "cargo-run" | "cargo-test" | "cargo-clippy" => {
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-cmd"),
                        "cargo_cmd",
                        &[
                            ("build", "build"),
                            ("run", "run"),
                            ("test", "test"),
                            ("check", "check"),
                            ("clippy", "clippy"),
                            ("bench", "bench"),
                            ("doc", "doc"),
                        ],
                    );
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-profile"),
                        "profile",
                        &[("debug", "debug (dev)"), ("release", "release (--release)")],
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-package"),
                        "package",
                        "e.g. glcode-cli",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-target-bin"),
                        "bin",
                        "bin name or example:demo",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-features"),
                        "features",
                        "feat1,feat2",
                    );
                    add_opt_check(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-all-features"),
                        "all_features",
                    );
                    add_opt_check(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-all-targets"),
                        "all_targets",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-target-triple"),
                        "target_triple",
                        "e.g. x86_64-unknown-linux-gnu",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cargo-extra-args"),
                        "extra_args",
                        "--offline --workspace",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-program-args"),
                        "program_args",
                        "--port 8080",
                    );
                }
                "go-build" => {
                    // GoLand-compatible Go Build layout:
                    // Run kind (Package / Directory / File) -> Target -> Output directory ->
                    // Run after build -> Go tool arguments -> Program arguments -> Run with sudo
                    // + Collapsible Cross-compilation (GOOS / GOARCH / tags / ldflags / -o).
                    let cur_kind = match cfg_snap.opt("go_kind") {
                        "directory" => "directory",
                        "file" => "file",
                        _ => "package",
                    };
                    let kind_lbl = form_label(&l10n.t("rc-go-run-kind"));
                    let kind_combo = gtk::ComboBoxText::new();
                    disable_combo_scroll(&kind_combo);
                    kind_combo.append(Some("package"), "Package");
                    kind_combo.append(Some("directory"), "Directory");
                    kind_combo.append(Some("file"), "File");
                    kind_combo.set_active_id(Some(cur_kind));
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        let ed_holder = Rc::clone(&ed_holder);
                        kind_combo.connect_changed(move |c| {
                            if let Some(id) = c.active_id() {
                                let v = id.to_string();
                                mutate(Box::new(move |cfg| {
                                    cfg.options.insert("go_kind".into(), v);
                                    if cfg.opt("go_action") == "run" {
                                        cfg.options.insert("go_action".into(), "build".into());
                                        cfg.options
                                            .insert("go_run_after_build".into(), "true".into());
                                    }
                                }));
                                if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                                    glib::idle_add_local_once(move || cb());
                                }
                            }
                        });
                    }
                    grid.attach(&kind_lbl, 0, row_idx, 1, 1);
                    grid.attach(&kind_combo, 1, row_idx, 2, 1);
                    row_idx += 1;

                    let target_lbl_key = match cur_kind {
                        "directory" => "rc-go-dir-path",
                        "file" => "rc-go-file-path",
                        _ => "rc-go-package-path",
                    };
                    let go_pkg_hint = {
                        let m = model.borrow();
                        match cur_kind {
                            "directory" => m
                                .go_main_packages
                                .first()
                                .map(|(rel, _)| format!("./{rel}"))
                                .unwrap_or_else(|| "./cmd/app".into()),
                            "file" => m
                                .go_main_packages
                                .first()
                                .map(|(rel, _)| format!("{rel}/main.go"))
                                .unwrap_or_else(|| "cmd/app/main.go".into()),
                            _ => m
                                .go_main_packages
                                .first()
                                .map(|(_, pkg)| pkg.clone())
                                .unwrap_or_else(|| "./cmd/app".into()),
                        }
                    };
                    let t_lbl = form_label(&l10n.t(target_lbl_key));
                    let t_ent = gtk::Entry::new();
                    t_ent.set_hexpand(true);
                    t_ent.set_text(cfg_snap.opt("go_target"));
                    t_ent.set_placeholder_text(Some(&go_pkg_hint));
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        t_ent.connect_changed(move |e| {
                            let v = e.text().to_string();
                            mutate(Box::new(move |cfg| {
                                cfg.options.insert("go_target".into(), v);
                            }));
                        });
                    }
                    grid.attach(&t_lbl, 0, row_idx, 1, 1);
                    if cur_kind == "directory" || cur_kind == "file" {
                        let t_btn = gtk::Button::with_label(&l10n.t("rc-browse"));
                        add_class(&t_btn, "glc-outline");
                        let dlg = dialog_c.clone();
                        let t_ent_c = t_ent.clone();
                        let ws = model.borrow().workspace_root.clone();
                        let is_dir = cur_kind == "directory";
                        t_btn.connect_clicked(move |_| {
                            if let Some(picked) = pick_dir_or_file(&dlg, is_dir, &ws) {
                                t_ent_c.set_text(&picked);
                            }
                        });
                        grid.attach(&t_ent, 1, row_idx, 1, 1);
                        grid.attach(&t_btn, 2, row_idx, 1, 1);
                    } else {
                        grid.attach(&t_ent, 1, row_idx, 2, 1);
                    }
                    row_idx += 1;

                    // Output directory (with Browse button)
                    let out_lbl = form_label(&l10n.t("rc-go-output-dir"));
                    let out_ent = gtk::Entry::new();
                    out_ent.set_hexpand(true);
                    out_ent.set_text(cfg_snap.opt("go_output_dir"));
                    out_ent.set_placeholder_text(Some("bin (optional; empty = temp dir)"));
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        out_ent.connect_changed(move |e| {
                            let v = e.text().to_string();
                            mutate(Box::new(move |cfg| {
                                cfg.options.insert("go_output_dir".into(), v);
                            }));
                        });
                    }
                    let out_btn = gtk::Button::with_label(&l10n.t("rc-browse"));
                    add_class(&out_btn, "glc-outline");
                    {
                        let dlg = dialog_c.clone();
                        let out_ent = out_ent.clone();
                        let ws = model.borrow().workspace_root.clone();
                        out_btn.connect_clicked(move |_| {
                            if let Some(dir) = pick_dir_or_file(&dlg, true, &ws) {
                                out_ent.set_text(&dir);
                            }
                        });
                    }
                    grid.attach(&out_lbl, 0, row_idx, 1, 1);
                    grid.attach(&out_ent, 1, row_idx, 1, 1);
                    grid.attach(&out_btn, 2, row_idx, 1, 1);
                    row_idx += 1;

                    // Run after build checkbox (normalized for legacy `go_action == "run"` configs too)
                    let chk_run_after =
                        gtk::CheckButton::with_label(&l10n.t("rc-go-run-after-build"));
                    chk_run_after.set_active(
                        cfg_snap.opt_bool("go_run_after_build")
                            || cfg_snap.opt("go_action") == "run",
                    );
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        chk_run_after.connect_toggled(move |c| {
                            let v = if c.is_active() { "true" } else { "false" }.to_string();
                            mutate(Box::new(move |cfg| {
                                cfg.options.insert("go_action".into(), "build".into());
                                cfg.options.insert("go_run_after_build".into(), v);
                            }));
                        });
                    }
                    grid.attach(&chk_run_after, 1, row_idx, 2, 1);
                    row_idx += 1;

                    // Go tool arguments + Race detector
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-go-tool-args"),
                        "go_tool_args",
                        "-tags integration -ldflags \"-s -w\"",
                    );
                    add_opt_check(&grid, &mut row_idx, &l10n.t("rc-go-race"), "go_race");

                    // Program arguments
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-program-args"),
                        "program_args",
                        "--config configs/config.yml --debug",
                    );

                    // Run with sudo checkbox (right under Program arguments, just like GoLand!)
                    let chk_sudo = gtk::CheckButton::with_label(&l10n.t("rc-run-with-sudo"));
                    chk_sudo.set_active(cfg_snap.run_with_sudo);
                    chk_sudo.set_tooltip_text(Some(&l10n.t("rc-run-with-sudo-hint")));
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        chk_sudo.connect_toggled(move |c| {
                            let v = c.is_active();
                            mutate(Box::new(move |cfg| cfg.run_with_sudo = v));
                        });
                    }
                    grid.attach(&chk_sudo, 1, row_idx, 2, 1);
                    row_idx += 1;

                    // Collapsible Cross-compilation & Advanced flags expander (auto-open if already set)
                    let adv_exp = gtk::Expander::new(Some(&l10n.t("rc-go-cross-compile")));
                    let has_adv = !cfg_snap.opt("goos").trim().is_empty()
                        || !cfg_snap.opt("goarch").trim().is_empty()
                        || !cfg_snap.opt("go_tags").trim().is_empty()
                        || !cfg_snap.opt("go_ldflags").trim().is_empty()
                        || !cfg_snap.opt("go_output").trim().is_empty();
                    adv_exp.set_expanded(has_adv);
                    let adv_grid = gtk::Grid::new();
                    adv_grid.set_row_spacing(6);
                    adv_grid.set_column_spacing(10);
                    adv_grid.set_margin_top(6);
                    let mut adv_row = 0i32;
                    add_opt_combo(
                        &adv_grid,
                        &mut adv_row,
                        &l10n.t("rc-go-os"),
                        "goos",
                        &[
                            ("", "Host default"),
                            ("linux", "linux"),
                            ("darwin", "darwin"),
                            ("windows", "windows"),
                            ("freebsd", "freebsd"),
                        ],
                    );
                    add_opt_combo(
                        &adv_grid,
                        &mut adv_row,
                        &l10n.t("rc-go-arch"),
                        "goarch",
                        &[
                            ("", "Host default"),
                            ("amd64", "amd64"),
                            ("arm64", "arm64"),
                            ("386", "386"),
                            ("wasm", "wasm"),
                        ],
                    );
                    add_opt_entry(
                        &adv_grid,
                        &mut adv_row,
                        &l10n.t("rc-go-tags"),
                        "go_tags",
                        "integration,netgo",
                    );
                    add_opt_entry(
                        &adv_grid,
                        &mut adv_row,
                        &l10n.t("rc-go-ldflags"),
                        "go_ldflags",
                        "-s -w",
                    );
                    add_opt_entry(
                        &adv_grid,
                        &mut adv_row,
                        &l10n.t("rc-go-output"),
                        "go_output",
                        "bin/app",
                    );
                    adv_exp.add(&adv_grid);
                    grid.attach(&adv_exp, 0, row_idx, 3, 1);
                    row_idx += 1;
                }
                "go-test" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-go-target"),
                        "go_target",
                        "./...",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-go-tool-args"),
                        "go_tool_args",
                        "-run TestName -count=1",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-go-tags"),
                        "go_tags",
                        "integration",
                    );
                    add_opt_check(&grid, &mut row_idx, &l10n.t("rc-go-race"), "go_race");
                    add_opt_check(&grid, &mut row_idx, "Verbose (-v)", "go_verbose");
                }
                "npm" => {
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-npm-pm"),
                        "npm_pm",
                        &[
                            ("npm", "npm"),
                            ("pnpm", "pnpm"),
                            ("yarn", "yarn"),
                            ("bun", "bun"),
                        ],
                    );
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-npm-cmd"),
                        "npm_cmd",
                        &[
                            ("run", "run"),
                            ("build", "build"),
                            ("test", "test"),
                            ("install", "install"),
                            ("exec", "exec"),
                        ],
                    );
                    let script_hint = {
                        let m = model.borrow();
                        if m.npm_scripts.is_empty() {
                            "build / dev / test".into()
                        } else {
                            m.npm_scripts.join(", ")
                        }
                    };
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-npm-script"),
                        "npm_script",
                        &script_hint,
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-npm-node-opts"),
                        "node_opts",
                        "--max-old-space-size=4096",
                    );
                    add_opt_entry(&grid, &mut row_idx, &l10n.t("rc-args"), "program_args", "");
                }
                "node" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-program"),
                        "node_entry",
                        "src/index.js",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-npm-node-opts"),
                        "node_opts",
                        "--inspect",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-program-args"),
                        "program_args",
                        "",
                    );
                }
                "python" | "pytest" => {
                    if cfg_snap.kind == "python" {
                        add_opt_combo(
                            &grid,
                            &mut row_idx,
                            &l10n.t("rc-py-mode"),
                            "py_mode",
                            &[("script", "Script path"), ("module", "Module (-m)")],
                        );
                    }
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-py-target"),
                        "py_target",
                        "main.py / tests",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-py-interpreter"),
                        "py_interpreter",
                        "python3 / .venv/bin/python",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-program-args"),
                        "program_args",
                        "",
                    );
                }
                "php-script" | "php-server" | "composer" | "phpunit" => {
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-php-mode"),
                        "php_mode",
                        &[
                            ("script", "PHP Script"),
                            ("server", "Built-in Web Server (-S)"),
                            ("composer", "Composer Script"),
                            ("phpunit", "PHPUnit"),
                        ],
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-php-target"),
                        "php_target",
                        "index.php / 127.0.0.1:8080 / test",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-php-docroot"),
                        "php_docroot",
                        "public",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-program-args"),
                        "program_args",
                        "",
                    );
                }
                "maven" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-maven-goals"),
                        "maven_goals",
                        "clean package",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-maven-profiles"),
                        "maven_profiles",
                        "prod",
                    );
                    add_opt_check(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-maven-skip-tests"),
                        "maven_skip_tests",
                    );
                    add_opt_entry(&grid, &mut row_idx, &l10n.t("rc-args"), "program_args", "");
                }
                "gradle" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-gradle-tasks"),
                        "gradle_tasks",
                        "clean build",
                    );
                    add_opt_check(
                        &grid,
                        &mut row_idx,
                        "Use Gradle Wrapper (./gradlew)",
                        "gradle_wrapper",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-args"),
                        "program_args",
                        "--info",
                    );
                }
                "make" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-make-target"),
                        "make_target",
                        "build",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-make-file"),
                        "make_file",
                        "Makefile",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-make-jobs"),
                        "make_jobs",
                        "4",
                    );
                    add_opt_entry(&grid, &mut row_idx, &l10n.t("rc-args"), "program_args", "");
                }
                "cmake" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cmake-build-dir"),
                        "cmake_build_dir",
                        "build",
                    );
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cmake-config"),
                        "cmake_config",
                        &[
                            ("Debug", "Debug"),
                            ("Release", "Release"),
                            ("RelWithDebInfo", "RelWithDebInfo"),
                            ("MinSizeRel", "MinSizeRel"),
                        ],
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-cmake-target"),
                        "cmake_target",
                        "all",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-args"),
                        "program_args",
                        "-j 4",
                    );
                }
                "docker-build" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-docker-file"),
                        "docker_file",
                        "Dockerfile",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-docker-tag"),
                        "docker_tag",
                        "myapp:latest",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-docker-context"),
                        "docker_context",
                        ".",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-args"),
                        "program_args",
                        "--no-cache",
                    );
                }
                "docker-compose" => {
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-docker-file"),
                        "docker_file",
                        "compose.yaml",
                    );
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-docker-action"),
                        "docker_action",
                        &[
                            ("up --build", "up --build"),
                            ("up -d", "up -d"),
                            ("build", "build"),
                            ("down", "down"),
                            ("restart", "restart"),
                        ],
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-docker-tag"),
                        "docker_tag",
                        "api postgres",
                    );
                    add_opt_entry(&grid, &mut row_idx, &l10n.t("rc-args"), "program_args", "");
                }
                "shell" => {
                    add_opt_combo(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-shell-mode"),
                        "shell_mode",
                        &[
                            ("text", &l10n.t("rc-shell-text")),
                            ("file", &l10n.t("rc-shell-file")),
                        ],
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-shell-interpreter"),
                        "shell_interpreter",
                        "/bin/bash",
                    );
                    add_opt_entry(
                        &grid,
                        &mut row_idx,
                        &l10n.t("rc-shell-file"),
                        "shell_file",
                        "scripts/build.sh",
                    );

                    let st_lbl = form_label(&l10n.t("rc-shell-text"));
                    st_lbl.set_valign(gtk::Align::Start);
                    let st_view = gtk::TextView::new();
                    st_view.set_monospace(true);
                    st_view.set_wrap_mode(gtk::WrapMode::WordChar);
                    if let Some(buf) = st_view.buffer() {
                        buf.set_text(cfg_snap.script_text.as_deref().unwrap_or(""));
                        let mutate = Rc::clone(&mutate_cfg);
                        buf.connect_changed(move |b| {
                            let txt = b
                                .text(&b.start_iter(), &b.end_iter(), false)
                                .map(|s| s.to_string())
                                .unwrap_or_default();
                            mutate(Box::new(move |cfg| cfg.script_text = Some(txt)));
                        });
                    }
                    let st_sw =
                        gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
                    st_sw.set_min_content_height(78);
                    st_sw.add(&st_view);
                    let st_fr = gtk::Frame::new(None);
                    st_fr.add(&st_sw);
                    grid.attach(&st_lbl, 0, row_idx, 1, 1);
                    grid.attach(&st_fr, 1, row_idx, 2, 1);
                    row_idx += 1;
                    add_opt_entry(&grid, &mut row_idx, &l10n.t("rc-args"), "program_args", "");
                }
                "compound" => {
                    let comp_lbl =
                        gtk::Label::new(Some(&l10n.t("rc-compound-members").to_uppercase()));
                    add_class(&comp_lbl, "glc-section-title");
                    comp_lbl.set_halign(gtk::Align::Start);
                    body.pack_start(&comp_lbl, false, false, 0);

                    let others: Vec<(String, String)> = model
                        .borrow()
                        .configs
                        .iter()
                        .filter(|c| c.id != sel_id && c.kind != "compound")
                        .map(|c| (c.id.clone(), c.name.clone()))
                        .collect();
                    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    for (oid, oname) in others {
                        let chk = gtk::CheckButton::with_label(&oname);
                        chk.set_active(cfg_snap.compound_members.contains(&oid));
                        let mutate = Rc::clone(&mutate_cfg);
                        let oid_c = oid.clone();
                        chk.connect_toggled(move |c| {
                            let on = c.is_active();
                            let oid_inner = oid_c.clone();
                            mutate(Box::new(move |cfg| {
                                if on {
                                    if !cfg.compound_members.contains(&oid_inner) {
                                        cfg.compound_members.push(oid_inner);
                                    }
                                } else {
                                    cfg.compound_members.retain(|x| x != &oid_inner);
                                }
                            }));
                        });
                        list_box.pack_start(&chk, false, false, 0);
                    }
                    body.pack_start(&list_box, false, false, 0);
                }
                _ => {
                    // Generic / Custom / Imported raw command editor
                    let p_lbl = form_label(&l10n.t("rc-program"));
                    let p_ent = gtk::Entry::new();
                    p_ent.set_hexpand(true);
                    p_ent.set_text(&cfg_snap.program);
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        p_ent.connect_changed(move |e| {
                            let v = e.text().to_string();
                            mutate(Box::new(move |cfg| cfg.program = v));
                        });
                    }
                    grid.attach(&p_lbl, 0, row_idx, 1, 1);
                    grid.attach(&p_ent, 1, row_idx, 2, 1);
                    row_idx += 1;

                    let a_lbl = form_label(&l10n.t("rc-args"));
                    let a_ent = gtk::Entry::new();
                    a_ent.set_hexpand(true);
                    a_ent.set_text(&cfg_snap.args.join(" "));
                    {
                        let mutate = Rc::clone(&mutate_cfg);
                        a_ent.connect_changed(move |e| {
                            let raw = e.text().to_string();
                            let parsed = split_shell_args(&raw);
                            mutate(Box::new(move |cfg| cfg.args = parsed));
                        });
                    }
                    grid.attach(&a_lbl, 0, row_idx, 1, 1);
                    grid.attach(&a_ent, 1, row_idx, 2, 1);
                    row_idx += 1;
                }
            }

            if cfg_snap.kind != "compound" {
                // Working directory with Browse button
                let wd_lbl = form_label(&l10n.t("rc-working-dir"));
                let wd_ent = gtk::Entry::new();
                wd_ent.set_hexpand(true);
                wd_ent.set_text(&cfg_snap.working_dir);
                {
                    let mutate = Rc::clone(&mutate_cfg);
                    wd_ent.connect_changed(move |e| {
                        let v = e.text().to_string();
                        mutate(Box::new(move |cfg| cfg.working_dir = v));
                    });
                }
                let wd_btn = gtk::Button::with_label(&l10n.t("rc-browse"));
                add_class(&wd_btn, "glc-outline");
                {
                    let dlg = dialog_c.clone();
                    let wd_ent = wd_ent.clone();
                    let ws = model.borrow().workspace_root.clone();
                    wd_btn.connect_clicked(move |_| {
                        if let Some(dir) = pick_dir_or_file(&dlg, true, &ws) {
                            wd_ent.set_text(&dir);
                        }
                    });
                }
                grid.attach(&wd_lbl, 0, row_idx, 1, 1);
                grid.attach(&wd_ent, 1, row_idx, 1, 1);
                grid.attach(&wd_btn, 2, row_idx, 1, 1);
                row_idx += 1;

                // Environment variables
                let env_lbl = form_label(&l10n.t("rc-env"));
                env_lbl.set_valign(gtk::Align::Start);
                let env_view = gtk::TextView::new();
                env_view.set_monospace(true);
                env_view.set_tooltip_text(Some(&l10n.t("rc-env-hint")));
                if let Some(buf) = env_view.buffer() {
                    buf.set_text(&format_env_entries(&cfg_snap.env));
                    let mutate = Rc::clone(&mutate_cfg);
                    buf.connect_changed(move |b| {
                        let raw = b
                            .text(&b.start_iter(), &b.end_iter(), false)
                            .map(|s| s.to_string())
                            .unwrap_or_default();
                        let map = parse_env_entries(&raw);
                        mutate(Box::new(move |cfg| cfg.env = map));
                    });
                }
                let env_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
                env_sw.set_min_content_height(56);
                env_sw.add(&env_view);
                let env_fr = gtk::Frame::new(None);
                env_fr.add(&env_sw);
                grid.attach(&env_lbl, 0, row_idx, 1, 1);
                grid.attach(&env_fr, 1, row_idx, 2, 1);
                row_idx += 1;

                // .env files
                let ef_lbl = form_label(&l10n.t("rc-env-files"));
                let ef_ent = gtk::Entry::new();
                ef_ent.set_hexpand(true);
                ef_ent.set_text(&cfg_snap.env_files.join(", "));
                ef_ent.set_placeholder_text(Some(".env, .env.local"));
                {
                    let mutate = Rc::clone(&mutate_cfg);
                    ef_ent.connect_changed(move |e| {
                        let files: Vec<String> = e
                            .text()
                            .split([',', ';'])
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        mutate(Box::new(move |cfg| cfg.env_files = files));
                    });
                }
                let ef_btn = gtk::Button::with_label(&l10n.t("rc-browse"));
                add_class(&ef_btn, "glc-outline");
                {
                    let dlg = dialog_c.clone();
                    let ef_ent = ef_ent.clone();
                    let ws = model.borrow().workspace_root.clone();
                    ef_btn.connect_clicked(move |_| {
                        if let Some(f) = pick_dir_or_file(&dlg, false, &ws) {
                            let cur = ef_ent.text().to_string();
                            let next = if cur.trim().is_empty() {
                                f
                            } else {
                                format!("{cur}, {f}")
                            };
                            ef_ent.set_text(&next);
                        }
                    });
                }
                grid.attach(&ef_lbl, 0, row_idx, 1, 1);
                grid.attach(&ef_ent, 1, row_idx, 1, 1);
                grid.attach(&ef_btn, 2, row_idx, 1, 1);
                let _ = row_idx;

                body.pack_start(&grid, false, false, 0);
            }

            // ---- Before Launch tasks section ----
            body.pack_start(
                &gtk::Separator::new(gtk::Orientation::Horizontal),
                false,
                false,
                4,
            );
            let bl_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let bl_title = gtk::Label::new(Some(&l10n.t("rc-before-launch").to_uppercase()));
            add_class(&bl_title, "glc-section-title");
            bl_title.set_halign(gtk::Align::Start);

            let bl_add_combo = gtk::ComboBoxText::new();
            disable_combo_scroll(&bl_add_combo);
            bl_add_combo.append(Some(""), &l10n.t("rc-before-launch-add"));
            {
                let m = model.borrow();
                for other in &m.configs {
                    if other.id != sel_id && !cfg_snap.before_launch.contains(&other.id) {
                        bl_add_combo.append(Some(&other.id), &other.name);
                    }
                }
            }
            bl_add_combo.set_active(Some(0));
            {
                let mutate = Rc::clone(&mutate_cfg);
                let ed_holder = Rc::clone(&ed_holder);
                bl_add_combo.connect_changed(move |c| {
                    let Some(id) = c.active_id() else { return };
                    let id_s = id.to_string();
                    if id_s.is_empty() {
                        return;
                    }
                    mutate(Box::new(move |cfg| {
                        if !cfg.before_launch.contains(&id_s) {
                            cfg.before_launch.push(id_s);
                        }
                    }));
                    if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                        glib::idle_add_local_once(move || cb());
                    }
                });
            }
            bl_header.pack_start(&bl_title, false, false, 0);
            bl_header.pack_end(&bl_add_combo, false, false, 0);
            body.pack_start(&bl_header, false, false, 0);

            if cfg_snap.before_launch.is_empty() {
                let none_lbl = gtk::Label::new(Some(&l10n.t("rc-before-launch-none")));
                add_class(&none_lbl, "glc-muted");
                add_class(&none_lbl, "glc-small");
                none_lbl.set_halign(gtk::Align::Start);
                body.pack_start(&none_lbl, false, false, 0);
            } else {
                let bl_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
                let all_names: BTreeMap<String, String> = model
                    .borrow()
                    .configs
                    .iter()
                    .map(|c| (c.id.clone(), c.name.clone()))
                    .collect();
                for dep_id in &cfg_snap.before_launch {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    let dname = all_names
                        .get(dep_id)
                        .cloned()
                        .unwrap_or_else(|| dep_id.clone());
                    let lbl = gtk::Label::new(Some(&format!("→ {dname}")));
                    lbl.set_halign(gtk::Align::Start);
                    let rm = gtk::Button::with_label("×");
                    add_class(&rm, "glc-tiny");
                    rm.set_relief(gtk::ReliefStyle::None);
                    {
                        let dep = dep_id.clone();
                        let mutate = Rc::clone(&mutate_cfg);
                        let ed_holder = Rc::clone(&ed_holder);
                        rm.connect_clicked(move |_| {
                            let dep_c = dep.clone();
                            mutate(Box::new(move |cfg| {
                                cfg.before_launch.retain(|x| x != &dep_c)
                            }));
                            if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                                glib::idle_add_local_once(move || cb());
                            }
                        });
                    }
                    row.pack_start(&lbl, true, true, 0);
                    row.pack_end(&rm, false, false, 0);
                    bl_box.pack_start(&row, false, false, 0);
                }
                body.pack_start(&bl_box, false, false, 0);
            }

            container.show_all();
        })
    };
    *rebuild_editor_holder.borrow_mut() = Some(Rc::clone(&rebuild_editor));

    // ---- Wire left tree selection ----
    {
        let model = Rc::clone(&model);
        let store = tree_store.clone();
        let syncing = Rc::clone(&syncing_tree);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        tree_view.selection().connect_changed(move |sel| {
            if syncing.get() {
                return;
            }
            if let Some((_, iter)) = sel.selected() {
                let is_hdr = store
                    .value(&iter, TCOL_IS_HEADER as i32)
                    .get::<bool>()
                    .unwrap_or(true);
                if is_hdr {
                    return;
                }
                let id = store
                    .value(&iter, TCOL_ID as i32)
                    .get::<String>()
                    .unwrap_or_default();
                if !id.is_empty() {
                    model.borrow_mut().selected_id = Some(id);
                    if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                        cb();
                    }
                }
            }
        });
    }

    // ---- Wire `+` Add Configuration categorized menu ----
    {
        let model = Rc::clone(&model);
        let tree_holder = Rc::clone(&rebuild_tree_holder);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        add_btn.connect_clicked(move |btn| {
            let menu = gtk::Menu::new();
            add_class(&menu, "glc-context-menu");
            menu.set_reserve_toggle_size(false);

            let mut by_group: Vec<(
                &'static str,
                Vec<&'static glcode_core::run_config::RunConfigTemplate>,
            )> = Vec::new();
            for tpl in builtin_run_templates() {
                if let Some((_, list)) = by_group.iter_mut().find(|(g, _)| *g == tpl.group) {
                    list.push(tpl);
                } else {
                    by_group.push((tpl.group, vec![tpl]));
                }
            }

            for (group_name, templates) in by_group {
                let grp_item = gtk::MenuItem::with_label(group_name);
                let sub = gtk::Menu::new();
                sub.set_reserve_toggle_size(false);
                for tpl in templates {
                    let item = gtk::MenuItem::with_label(tpl.label);
                    item.set_tooltip_text(Some(tpl.description));
                    let model = Rc::clone(&model);
                    let tree_holder = Rc::clone(&tree_holder);
                    let ed_holder = Rc::clone(&ed_holder);
                    let kind = tpl.kind;
                    let label = tpl.label;
                    item.connect_activate(move |_| {
                        let new_id = {
                            let mut m = model.borrow_mut();
                            let id = generate_unique_config_id(kind, &m.configs);
                            let mut cfg = RunConfiguration::from_template(kind, label);
                            cfg.id = id.clone();
                            if kind == "go-build" {
                                if let Some((_, pkg_path)) = m.go_main_packages.first().cloned() {
                                    cfg.name = format!("go build {pkg_path}");
                                    cfg.options.insert("go_kind".into(), "package".into());
                                    cfg.options.insert("go_target".into(), pkg_path);
                                    cfg.options
                                        .insert("go_run_after_build".into(), "true".into());
                                    cfg.sync_command_from_options();
                                }
                            }
                            m.configs.push(cfg);
                            m.selected_id = Some(id.clone());
                            id
                        };
                        let _ = new_id;
                        if let Some(cb) = tree_holder.borrow().as_ref().cloned() {
                            cb();
                        }
                        if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                            cb();
                        }
                    });
                    sub.append(&item);
                }
                grp_item.set_submenu(Some(&sub));
                menu.append(&grp_item);
            }

            menu.show_all();
            ACTIVE_ADD_MENU.with(|slot| *slot.borrow_mut() = Some(menu.clone()));
            menu.popup_at_widget(btn, gdk::Gravity::SouthWest, gdk::Gravity::NorthWest, None);
        });
    }

    // ---- Wire `-` Remove ----
    {
        let model = Rc::clone(&model);
        let tree_holder = Rc::clone(&rebuild_tree_holder);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        del_btn.connect_clicked(move |_| {
            {
                let mut m = model.borrow_mut();
                if let Some(sel) = m.selected_id.clone() {
                    m.configs.retain(|c| c.id != sel);
                    m.deleted_ids.push(sel);
                    m.selected_id = m.configs.first().map(|c| c.id.clone());
                }
            }
            if let Some(cb) = tree_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    // ---- Wire Duplicate ----
    {
        let model = Rc::clone(&model);
        let tree_holder = Rc::clone(&rebuild_tree_holder);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        dup_btn.connect_clicked(move |_| {
            {
                let mut m = model.borrow_mut();
                if let Some(sel) = m.selected_id.clone() {
                    if let Some(mut copy) = m.configs.iter().find(|c| c.id == sel).cloned() {
                        copy.name = format!("{} (Copy)", copy.name);
                        copy.id = generate_unique_config_id(&copy.name, &m.configs);
                        let id = copy.id.clone();
                        m.configs.push(copy);
                        m.selected_id = Some(id);
                    }
                }
            }
            if let Some(cb) = tree_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    // ---- Wire Auto-detect ----
    {
        let app = Rc::clone(app);
        let model = Rc::clone(&model);
        let tree_holder = Rc::clone(&rebuild_tree_holder);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        detect_btn.connect_clicked(move |_| {
            let discovered = {
                let mut wb = app.state.borrow_mut();
                wb.rediscover_run_configurations();
                wb.auto_run_configs.clone()
            };
            {
                let mut m = model.borrow_mut();
                for d in discovered {
                    if !m.configs.iter().any(|c| c.id == d.id) {
                        m.configs.push(d);
                    }
                }
                if m.selected_id.is_none() {
                    m.selected_id = m.configs.first().map(|c| c.id.clone());
                }
            }
            if let Some(cb) = tree_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    // ---- Wire Import .idea ----
    {
        let app = Rc::clone(app);
        let model = Rc::clone(&model);
        let tree_holder = Rc::clone(&rebuild_tree_holder);
        let ed_holder = Rc::clone(&rebuild_editor_holder);
        idea_btn.connect_clicked(move |_| {
            let imported =
                glcode_core::idea_import::import_from_idea_dir(&app.state.borrow().workspace_root);
            let count = imported.run_configs.len();
            {
                let mut m = model.borrow_mut();
                for rc in imported.run_configs {
                    if !m.configs.iter().any(|c| c.id == rc.id) {
                        m.selected_id = Some(rc.id.clone());
                        m.configs.push(rc);
                    }
                }
            }
            let msg = app
                .state
                .borrow()
                .l10n
                .t_args("rc-imported", &[("count", &count.to_string())]);
            app.state.borrow_mut().status_message = msg;
            app.refresh_status();
            if let Some(cb) = tree_holder.borrow().as_ref().cloned() {
                cb();
            }
            if let Some(cb) = ed_holder.borrow().as_ref().cloned() {
                cb();
            }
        });
    }

    // Persist helper shared by Apply / OK / Run
    let persist_changes = {
        let app = Rc::clone(app);
        let model = Rc::clone(&model);
        Rc::new(move || -> Option<RunConfiguration> {
            let m = model.borrow();
            let mut wb = app.state.borrow_mut();
            for del_id in &m.deleted_ids {
                let _ = wb.delete_run_configuration(del_id);
                wb.auto_run_configs.retain(|c| &c.id != del_id);
            }
            for cfg in &m.configs {
                // Save user-created or modified configs (skip untouched `auto:*` unless selected/customized? Actually saving edited or user configs into `.glcode/run` is clean and explicit!)
                if !cfg.id.starts_with("auto:") || cfg.store_as_project_file {
                    let _ = wb.save_run_configuration(cfg.clone());
                }
            }
            if let Some(ref sel) = m.selected_id {
                wb.active_run_config_id = Some(sel.clone());
                m.configs.iter().find(|c| &c.id == sel).cloned()
            } else {
                None
            }
        })
    };

    rebuild_tree();
    rebuild_editor();
    dialog.show_all();
    let resp = loop {
        let r = dialog.run();
        if r == gtk::ResponseType::Other(1) {
            let _ = persist_changes();
            app.refresh_header();
            continue;
        }
        break r;
    };
    ACTIVE_ADD_MENU.with(|slot| *slot.borrow_mut() = None);
    dialog.hide();
    unsafe {
        dialog.destroy();
    }
    // The rebuild closures and their holders reference each other: break the cycles.
    rebuild_tree_holder.borrow_mut().take();
    rebuild_editor_holder.borrow_mut().take();

    match resp {
        gtk::ResponseType::Ok => {
            let _ = persist_changes();
            app.refresh_header();
        }
        gtk::ResponseType::Apply => {
            let chosen = persist_changes();
            app.refresh_header();
            if let Some(cfg) = chosen {
                launch_configuration(app, cfg);
            }
        }
        _ => {}
    }
}

/// Builds and displays the JetBrains-style Run/Build Configurations toolbar dropdown popover
/// showing Saved Configurations, Auto-detected Build/Run targets, and "Edit Configurations…".
pub(crate) fn populate_run_menu_popover(app: &Rc<App>, pop_box: &gtk::Box, popover: &gtk::Popover) {
    for child in pop_box.children() {
        pop_box.remove(&child);
    }
    let scale = app.window.scale_factor();
    let (saved, auto_cfgs, markers, active_id, accent, success, muted, l10n) = {
        let wb = app.state.borrow();
        (
            wb.run_configs.clone(),
            wb.auto_run_configs.clone(),
            wb.index
                .run_markers()
                .iter()
                .take(24)
                .cloned()
                .collect::<Vec<_>>(),
            wb.active_run_config_id.clone(),
            wb.theme.ui.accent.clone(),
            wb.theme.ui.success.clone(),
            wb.theme.ui.text_muted.clone(),
            wb.l10n.clone(),
        )
    };

    // Edit Configurations… right at the top (just like JetBrains!)
    let edit_btn = gtk::Button::new();
    edit_btn.set_relief(gtk::ReliefStyle::None);
    let eh = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    eh.pack_start(
        &icon_image(IconId::Sliders, &accent, 15, scale),
        false,
        false,
        0,
    );
    let elbl = gtk::Label::new(Some(&l10n.t("rc-edit-configs")));
    add_class(&elbl, "glc-bold");
    elbl.set_halign(gtk::Align::Start);
    eh.pack_start(&elbl, true, true, 0);
    let ekbd = gtk::Label::new(Some(
        app.state
            .borrow()
            .keymap
            .shortcut_for("glcode.editRunConfigurations")
            .unwrap_or("Alt+Shift+F10"),
    ));
    add_class(&ekbd, "glc-kbd");
    eh.pack_end(&ekbd, false, false, 0);
    edit_btn.add(&eh);
    {
        let app_c = Rc::clone(app);
        let pop_c = popover.clone();
        edit_btn.connect_clicked(move |_| {
            pop_c.popdown();
            let app_c = Rc::clone(&app_c);
            glib::idle_add_local_once(move || show_run_config_dialog(&app_c, None));
        });
    }
    pop_box.pack_start(&edit_btn, false, false, 0);
    pop_box.pack_start(
        &gtk::Separator::new(gtk::Orientation::Horizontal),
        false,
        false,
        3,
    );

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_max_content_height(360);
    sw.set_propagate_natural_height(true);
    sw.add(&list_box);
    pop_box.pack_start(&sw, true, true, 0);

    let add_header = |title: &str| {
        let l = gtk::Label::new(Some(&title.to_uppercase()));
        add_class(&l, "glc-section-title");
        l.set_halign(gtk::Align::Start);
        l.set_margin_start(8);
        l.set_margin_top(6);
        l.set_margin_bottom(2);
        list_box.pack_start(&l, false, false, 0);
    };

    let add_entry =
        |id: String, name: String, kind_label: String, is_build: bool, is_active: bool| {
            let btn = gtk::Button::new();
            btn.set_relief(gtk::ReliefStyle::None);
            if is_active {
                add_class(&btn, "glc-active");
            }
            let h = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = if is_build {
                IconId::Hammer
            } else {
                IconId::Play
            };
            let tint = if is_build { &accent } else { &success };
            h.pack_start(&icon_image(icon, tint, 14, scale), false, false, 0);
            let name_lbl = gtk::Label::new(Some(&name));
            name_lbl.set_halign(gtk::Align::Start);
            name_lbl.set_ellipsize(pango::EllipsizeMode::End);
            name_lbl.set_max_width_chars(28);
            h.pack_start(&name_lbl, true, true, 0);
            let kind_lbl = gtk::Label::new(Some(&kind_label));
            add_class(&kind_lbl, "glc-muted");
            add_class(&kind_lbl, "glc-small");
            h.pack_end(&kind_lbl, false, false, 0);
            btn.add(&h);

            let app_c = Rc::clone(app);
            let pop_c = popover.clone();
            btn.connect_clicked(move |_| {
                pop_c.popdown();
                app_c.state.borrow_mut().active_run_config_id = Some(id.clone());
                app_c.refresh_header();
            });
            list_box.pack_start(&btn, false, false, 0);
        };

    if !saved.is_empty() {
        add_header(&l10n.t("rc-saved-group"));
        for c in &saved {
            let active = active_id.as_deref() == Some(c.id.as_str());
            add_entry(
                c.id.clone(),
                c.name.clone(),
                template_label(&c.kind).to_string(),
                c.is_build_target,
                active,
            );
        }
    }

    let mut shown_auto = false;
    for c in &auto_cfgs {
        if saved.iter().any(|s| s.id == c.id) {
            continue;
        }
        if !shown_auto {
            add_header(&l10n.t("rc-detected-group"));
            shown_auto = true;
        }
        let active = active_id.as_deref() == Some(c.id.as_str());
        add_entry(
            c.id.clone(),
            c.name.clone(),
            template_label(&c.kind).to_string(),
            c.is_build_target,
            active,
        );
    }

    for m in &markers {
        if saved.iter().any(|s| s.id == m.id) || auto_cfgs.iter().any(|a| a.id == m.id) {
            continue;
        }
        if !shown_auto {
            add_header(&l10n.t("rc-detected-group"));
            shown_auto = true;
        }
        let active = active_id.as_deref() == Some(m.id.as_str());
        add_entry(
            m.id.clone(),
            m.display_name.clone(),
            m.kind.label().to_string(),
            false,
            active,
        );
    }

    if saved.is_empty() && !shown_auto {
        let empty = gtk::Label::new(Some(&l10n.t("ui-no-run-configs")));
        add_class(&empty, "glc-muted");
        empty.set_margin_top(10);
        empty.set_margin_bottom(10);
        list_box.pack_start(&empty, false, false, 0);
    }

    let _ = muted;
    pop_box.show_all();
}
