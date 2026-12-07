//! Project loading splash dialog with real-time progress bar, stage status, and elapsed timer.
//!
//! Runs [`WorkbenchState::open_workspace_with_progress`] on a background worker thread so the
//! GTK main loop stays responsive and paints smooth progress updates during project startup or
//! project switching.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use glcode_core::l10n::Localizer;
use glcode_core::security::format_duration_ms;
use gtk::prelude::*;

use super::assets;
use super::style::add_class;
use crate::workbench::{WorkbenchState, WorkspaceLoadProgress};

/// The splash appears only when loading takes longer than this: a fast project opens straight
/// into the IDE window, with no splash to build, map and then wait on.
/// Measured from the start of the load (which begins with the process, in parallel with GTK).
const SPLASH_DELAY: Duration = Duration::from_millis(400);

/// A workspace load running on a background thread (see [`start_loading`]).
pub(crate) struct PendingLoad {
    root: std::path::PathBuf,
    prog_rx: mpsc::Receiver<WorkspaceLoadProgress>,
    done_rx: mpsc::Receiver<Result<WorkbenchState, String>>,
    started: Instant,
}

/// Starts opening `workspace_root` on a worker thread right away — before GTK is initialised,
/// the theme is parsed or any window exists — so loading overlaps the rest of startup.
pub(crate) fn start_loading(workspace_root: &Path) -> PendingLoad {
    let (prog_tx, prog_rx) = mpsc::channel::<WorkspaceLoadProgress>();
    let (done_tx, done_rx) = mpsc::channel::<Result<WorkbenchState, String>>();
    let dir_owned = workspace_root.to_path_buf();
    let spawned = thread::Builder::new()
        .name("glcode-workspace-loader".into())
        .spawn(move || {
            // Instant open from the index cache; the GUI verifies it after the first frame
            // (`App::start_deferred_verification`).
            let res = WorkbenchState::open_workspace_deferred_with_progress(&dir_owned, |p| {
                let _ = prog_tx.send(p);
            });
            let _ = done_tx.send(res);
        });
    if let Err(e) = spawned {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Err(format!("failed to start the workspace loader: {e}")));
        let (_ptx, prx) = mpsc::channel();
        return PendingLoad {
            root: workspace_root.to_path_buf(),
            prog_rx: prx,
            done_rx: rx,
            started: Instant::now(),
        };
    }
    PendingLoad {
        root: workspace_root.to_path_buf(),
        prog_rx,
        done_rx,
        started: Instant::now(),
    }
}

/// Opens `workspace_root`, showing the splash only if it takes a while.
pub(crate) fn load_workspace_with_splash(
    workspace_root: &Path,
    l10n: &Localizer,
    parent: Option<&gtk::Window>,
) -> Result<WorkbenchState, String> {
    finish_loading(start_loading(workspace_root), l10n, parent)
}

fn shorten_home(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Some(home) = dirs::home_dir() {
        let h = home.to_string_lossy();
        if let Some(rest) = raw.strip_prefix(h.as_ref()) {
            return format!("~{rest}");
        }
    }
    raw
}

/// Opens `workspace_root` on a background thread while showing a themed splash/loading window
/// with live progress bar, current stage text, and elapsed timer.
pub(crate) fn finish_loading(
    pending: PendingLoad,
    l10n: &Localizer,
    parent: Option<&gtk::Window>,
) -> Result<WorkbenchState, String> {
    let PendingLoad {
        root,
        prog_rx,
        done_rx,
        started,
    } = pending;
    // Fast path: most projects finish (or have already finished, while GTK started) within
    // the delay. No splash at all then.
    let wait = SPLASH_DELAY.saturating_sub(started.elapsed());
    match done_rx.recv_timeout(wait) {
        Ok(res) => return res,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err("Workspace loader terminated unexpectedly".into())
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {}
    }
    let workspace_root = root.as_path();
    let project_name = workspace_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace")
        .to_string();
    let short_path = shorten_home(workspace_root);

    let win = gtk::Window::new(gtk::WindowType::Toplevel);
    win.set_title(&format!("{} — GLCode", l10n.t("load-opening-project")));
    win.set_decorated(false);
    win.set_resizable(false);
    win.set_default_size(470, 210);
    win.set_size_request(470, 210);
    win.set_type_hint(gdk::WindowTypeHint::Splashscreen);
    win.set_icon_list(&assets::app_icon_list());
    add_class(&win, "glc-splash");

    if let Some(p) = parent {
        win.set_transient_for(Some(p));
        win.set_modal(true);
        win.set_position(gtk::WindowPosition::CenterOnParent);
    } else {
        win.set_position(gtk::WindowPosition::Center);
    }

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    win.add(&outer);

    let accent_strip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    add_class(&accent_strip, "glc-splash-accent");
    accent_strip.set_size_request(-1, 3);
    outer.pack_start(&accent_strip, false, false, 0);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 14);
    body.set_margin_start(24);
    body.set_margin_end(24);
    body.set_margin_top(20);
    body.set_margin_bottom(20);
    outer.pack_start(&body, true, true, 0);

    // Header: logo + brand + version
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    let logo = assets::app_logo_image(44, win.scale_factor());
    logo.set_valign(gtk::Align::Center);
    head.pack_start(&logo, false, false, 0);

    let title_col = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let brand_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let brand = gtk::Label::new(Some("GLCode IDE"));
    add_class(&brand, "glc-splash-title");
    brand.set_halign(gtk::Align::Start);
    let ver = gtk::Label::new(Some(env!("CARGO_PKG_VERSION")));
    add_class(&ver, "glc-pill");
    add_class(&ver, "glc-accent");
    ver.set_valign(gtk::Align::Center);
    brand_row.pack_start(&brand, false, false, 0);
    brand_row.pack_start(&ver, false, false, 0);

    let opening_lbl = gtk::Label::new(Some(&format!(
        "{}: {project_name}",
        l10n.t("load-opening-project")
    )));
    add_class(&opening_lbl, "glc-splash-project");
    opening_lbl.set_halign(gtk::Align::Start);
    opening_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let path_lbl = gtk::Label::new(Some(&short_path));
    add_class(&path_lbl, "glc-muted");
    add_class(&path_lbl, "glc-small");
    path_lbl.set_halign(gtk::Align::Start);
    path_lbl.set_ellipsize(pango::EllipsizeMode::Middle);

    title_col.pack_start(&brand_row, false, false, 0);
    title_col.pack_start(&opening_lbl, false, false, 0);
    title_col.pack_start(&path_lbl, false, false, 0);
    head.pack_start(&title_col, true, true, 0);
    body.pack_start(&head, false, false, 0);

    // Progress section: stage label + elapsed timer + progress bar
    let prog_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    prog_box.set_valign(gtk::Align::End);

    let stage_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let stage_lbl = gtk::Label::new(Some(&l10n.t("load-stage-init")));
    add_class(&stage_lbl, "glc-small");
    stage_lbl.set_halign(gtk::Align::Start);
    stage_lbl.set_ellipsize(pango::EllipsizeMode::End);

    let timer_lbl = gtk::Label::new(Some("0 ms · 5%"));
    add_class(&timer_lbl, "glc-muted");
    add_class(&timer_lbl, "glc-small");
    add_class(&timer_lbl, "glc-mono");
    timer_lbl.set_halign(gtk::Align::End);

    stage_row.pack_start(&stage_lbl, true, true, 0);
    stage_row.pack_end(&timer_lbl, false, false, 0);

    let progress_bar = gtk::ProgressBar::new();
    progress_bar.set_fraction(0.05);
    progress_bar.set_show_text(false);

    prog_box.pack_start(&stage_row, false, false, 0);
    prog_box.pack_start(&progress_bar, false, false, 0);
    body.pack_end(&prog_box, false, false, 0);

    win.show_all();
    while gtk::events_pending() {
        gtk::main_iteration();
    }
    glcode_common::startup::mark("splash shown");

    let result_slot: Rc<RefCell<Option<Result<WorkbenchState, String>>>> =
        Rc::new(RefCell::new(None));
    let target_frac = Rc::new(Cell::new(0.05f64));
    let shown_frac = Rc::new(Cell::new(0.05f64));
    let finished_at: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));

    {
        let l10n = l10n.clone();
        let stage_lbl = stage_lbl.clone();
        let timer_lbl = timer_lbl.clone();
        let progress_bar = progress_bar.clone();
        let result_slot = Rc::clone(&result_slot);
        let target_frac = Rc::clone(&target_frac);
        let shown_frac = Rc::clone(&shown_frac);
        let finished_at = Rc::clone(&finished_at);

        glib::timeout_add_local(Duration::from_millis(20), move || {
            while let Ok(p) = prog_rx.try_recv() {
                let mut text = l10n.t(p.stage_key);
                if !p.detail.is_empty() && p.stage_key == "load-stage-run" {
                    text.push_str(&format!(" ({})", p.detail));
                }
                stage_lbl.set_text(&text);
                target_frac.set(p.fraction.clamp(0.05, 1.0));
            }

            if result_slot.borrow().is_none() {
                if let Ok(res) = done_rx.try_recv() {
                    *result_slot.borrow_mut() = Some(res);
                    target_frac.set(1.0);
                    stage_lbl.set_text(&l10n.t("load-stage-ready"));
                    finished_at.set(Some(Instant::now()));
                }
            }

            let cur = shown_frac.get();
            let tgt = target_frac.get();
            let next = if result_slot.borrow().is_some() {
                (cur + 0.25).min(1.0)
            } else if tgt > cur {
                (cur + (tgt - cur) * 0.35).min(tgt)
            } else {
                // Gentle crawl so long indexing still visibly moves.
                (cur + 0.004).min(0.95)
            };
            shown_frac.set(next);
            progress_bar.set_fraction(next);

            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            let pct = (next * 100.0).round() as u32;
            timer_lbl.set_text(&format!("{} · {pct}%", format_duration_ms(elapsed_ms)));

            // Done: switch to the IDE immediately (no minimum display time, no settle delay).
            if finished_at.get().is_some() {
                gtk::main_quit();
                return glib::ControlFlow::Break;
            }

            glib::ControlFlow::Continue
        });
    }

    gtk::main();

    win.hide();
    unsafe {
        win.destroy();
    }
    while gtk::events_pending() {
        gtk::main_iteration();
    }

    let out = result_slot
        .borrow_mut()
        .take()
        .unwrap_or_else(|| Err("Workspace loader terminated unexpectedly".into()));
    out
}
