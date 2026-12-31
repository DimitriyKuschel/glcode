//! AI Code Review window for Git Commits and GitLab Merge Requests with optional
//! automatic or selective publishing of inline discussions & summary notes to GitLab.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use glcode_core::agent_run::find_harness;
use glcode_core::agents::HarnessKind;
use glcode_core::integrations::{
    build_ai_review_prompt, build_review_fix_prompt, parse_ai_review_report, AiReviewComment,
    AiReviewReport, GitLabClient, GitLabMrDiffFile, GitLabMrDiffRefs, GitLabMrRecord,
    IntegrationsConfig, PublishReviewResult,
};
use gtk::prelude::*;

use super::agent_chat::ChatTarget;
use super::style::{add_class, set_class};
use super::terminal::TerminalView;
use super::App;

#[derive(Debug, Clone)]
enum ReviewTarget {
    Commit {
        sha: String,
        short_sha: String,
        subject: String,
    },
    MergeRequest {
        mr: Box<GitLabMrRecord>,
    },
}

#[derive(Debug, Clone)]
enum PublishDest {
    Mr {
        iid: u64,
        label: String,
        diff_refs: Option<GitLabMrDiffRefs>,
    },
    Commit {
        sha: String,
        label: String,
    },
}

struct LoadedDiff {
    diff_text: String,
    files_count: usize,
    diff_refs: Option<GitLabMrDiffRefs>,
    linked_mrs: Vec<GitLabMrRecord>,
    error: Option<String>,
}

struct ReviewDialogState {
    target: ReviewTarget,
    review_id: String,
    diff_file_path: PathBuf,
    output_json_path: PathBuf,
    diff_text: String,
    destinations: Vec<PublishDest>,
    report: AiReviewReport,
    comment_checks: Vec<(AiReviewComment, gtk::CheckButton)>,
    running: bool,
    publishing: bool,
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

fn clear_box(b: &gtk::Box) {
    for c in b.children() {
        b.remove(&c);
    }
}

fn severity_pill_class(sev: &str) -> &'static str {
    match sev.trim().to_ascii_lowercase().as_str() {
        "critical" | "error" | "bug" => "glc-pill-err",
        "warning" | "warn" => "glc-pill-warn",
        "nit" | "info" => "glc-pill-muted",
        _ => "glc-pill-ok",
    }
}

/// Opens the AI Code Review window targeting a specific Git commit.
pub(crate) fn show_commit_review_dialog(
    app: &Rc<App>,
    sha: String,
    short_sha: String,
    subject: String,
) {
    open_review_window(
        app,
        ReviewTarget::Commit {
            sha,
            short_sha,
            subject,
        },
    );
}

/// Opens the AI Code Review window targeting a GitLab Merge Request.
pub(crate) fn show_mr_review_dialog(app: &Rc<App>, mr: GitLabMrRecord) {
    open_review_window(app, ReviewTarget::MergeRequest { mr: Box::new(mr) });
}

/// The reviewed change as the agent prompts name it.
fn target_label(target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Commit {
            short_sha, subject, ..
        } => format!("Git commit {short_sha} (`{subject}`)"),
        ReviewTarget::MergeRequest { mr } => format!(
            "GitLab Merge Request !{}: `{}` (`{}` -> `{}`)",
            mr.mr.iid, mr.mr.title, mr.mr.source_branch, mr.mr.target_branch
        ),
    }
}

/// Fills the "Fix with Agent" menu: a new chat with each installed CLI, then the chats that
/// can take a message now. Each sends the checked findings; `status` tells when none is.
fn fill_fix_menu(
    app: &Rc<App>,
    menu: &gtk::Menu,
    state: &Rc<RefCell<ReviewDialogState>>,
    status: &gtk::Label,
) {
    for child in menu.children() {
        menu.remove(&child);
    }
    let chat = &app.panels.agents_panel.chat;
    chat.ensure_loaded(app);
    let mut targets: Vec<(String, ChatTarget)> = HarnessKind::ALL
        .into_iter()
        .filter(|h| find_harness(*h).is_some())
        .map(|h| {
            let label = app.t_args("rev-fix-new-chat", &[("cli", h.display_name())]);
            (label, ChatTarget::New(h))
        })
        .collect();
    let new_count = targets.len();
    targets.extend(
        chat.idle_chats()
            .into_iter()
            .take(10)
            .map(|(id, label)| (label, ChatTarget::Existing(id))),
    );
    if targets.is_empty() {
        let item = gtk::MenuItem::with_label(&app.t("rev-fix-none"));
        item.set_sensitive(false);
        menu.append(&item);
    }
    for (i, (label, target)) in targets.into_iter().enumerate() {
        if i == new_count && new_count > 0 {
            menu.append(&gtk::SeparatorMenuItem::new());
        }
        let item = gtk::MenuItem::with_label(&label);
        let (app, state, status) = (Rc::clone(app), Rc::clone(state), status.clone());
        item.connect_activate(move |_| {
            let (label, selected) = {
                let st = state.borrow();
                let selected: Vec<AiReviewComment> = st
                    .comment_checks
                    .iter()
                    .filter(|(_, chk)| chk.is_active())
                    .map(|(c, _)| c.clone())
                    .collect();
                (target_label(&st.target), selected)
            };
            if selected.is_empty() {
                status.set_text(&app.t("rev-fix-select"));
                return;
            }
            let prompt = build_review_fix_prompt(&label, &selected);
            app.panels
                .agents_panel
                .send_to_chat(&app, target.clone(), &prompt);
            app.window.present();
        });
        menu.append(&item);
    }
    menu.show_all();
}

fn format_mr_diff_files(files: &[GitLabMrDiffFile]) -> String {
    let mut out = String::new();
    for f in files {
        out.push_str(&format!(
            "diff --git a/{} b/{}\n--- a/{}\n+++ b/{}\n{}\n",
            f.old_path, f.new_path, f.old_path, f.new_path, f.diff
        ));
    }
    out
}

fn open_review_window(app: &Rc<App>, target: ReviewTarget) {
    // Fix with Agent lists the project's chats: load them while the review runs.
    app.panels.agents_panel.chat.ensure_loaded(app);
    let root = app.state.borrow().workspace_root.clone();
    let cfg = IntegrationsConfig::load(&root);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let review_id = match &target {
        ReviewTarget::Commit { short_sha, .. } => format!("commit-{short_sha}-{stamp}"),
        ReviewTarget::MergeRequest { mr } => format!("mr-{}-{stamp}", mr.mr.iid),
    };
    let reviews_dir = root.join(".glcode").join("reviews");
    let diff_file_path = reviews_dir.join(format!("diff-{review_id}.patch"));
    let output_json_path = reviews_dir.join(format!("review-{review_id}.json"));

    let target_heading = match &target {
        ReviewTarget::Commit {
            short_sha, subject, ..
        } => format!("Commit {short_sha} — {subject}"),
        ReviewTarget::MergeRequest { mr } => format!(
            "MR !{}: {} ({} → {})",
            mr.mr.iid, mr.mr.title, mr.mr.source_branch, mr.mr.target_branch
        ),
    };

    let win = gtk::Window::new(gtk::WindowType::Toplevel);
    win.set_title(&format!("{} — GLCode", app.t("rev-title")));
    win.set_transient_for(Some(&app.window));
    win.set_destroy_with_parent(true);
    win.set_default_size(780, 600);
    win.set_position(gtk::WindowPosition::CenterOnParent);

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
    outer.set_margin_top(12);
    outer.set_margin_bottom(12);
    outer.set_margin_start(14);
    outer.set_margin_end(14);

    // ---- Header card ----
    let hdr_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
    add_class(&hdr_card, "glc-card");
    let hdr_top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title_lbl = gtk::Label::new(Some(&target_heading));
    title_lbl.set_halign(gtk::Align::Start);
    title_lbl.set_ellipsize(pango::EllipsizeMode::End);
    add_class(&title_lbl, "glc-bold");
    let diff_pill = gtk::Label::new(Some("Loading diff…"));
    add_class(&diff_pill, "glc-pill");
    add_class(&diff_pill, "glc-pill-muted");
    hdr_top.pack_start(&title_lbl, true, true, 0);
    hdr_top.pack_end(&diff_pill, false, false, 0);

    let dest_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let dest_lbl = gtk::Label::new(Some(&format!("{}:", app.t("rev-target-gitlab"))));
    add_class(&dest_lbl, "glc-dim");
    let dest_combo = gtk::ComboBoxText::new();
    disable_combo_scroll(&dest_combo);
    dest_row.pack_start(&dest_lbl, false, false, 0);
    dest_row.pack_start(&dest_combo, true, true, 0);

    hdr_card.pack_start(&hdr_top, false, false, 0);
    hdr_card.pack_start(&dest_row, false, false, 0);

    let gitlab_configured =
        !cfg.gitlab.project_path.trim().is_empty() && cfg.gitlab.resolved_token().is_some();
    if !gitlab_configured {
        let warn = gtk::Label::new(Some(&app.t("rev-gitlab-missing")));
        warn.set_halign(gtk::Align::Start);
        warn.set_line_wrap(true);
        add_class(&warn, "glc-pill-warn");
        hdr_card.pack_start(&warn, false, false, 2);
    }

    // ---- Agent & options row ----
    let ctrl_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let harness_combo = gtk::ComboBoxText::new();
    harness_combo.append(Some("agy"), "Antigravity CLI (agy)");
    harness_combo.append(Some("claude"), "Claude Code (claude)");
    harness_combo.append(Some("codex"), "Codex CLI (codex)");
    harness_combo.append(Some("opencode"), "OpenCode (opencode)");
    {
        let wb = app.state.borrow();
        let first = wb
            .ai_harnesses
            .iter()
            .find(|h| h.installed_path.is_some())
            .map(|h| h.kind.binary_name())
            .unwrap_or("agy");
        harness_combo.set_active_id(Some(first));
    }
    disable_combo_scroll(&harness_combo);

    let auto_pub_check = gtk::CheckButton::with_label(&app.t("rev-auto-publish"));
    auto_pub_check.set_can_focus(false);
    auto_pub_check.set_sensitive(gitlab_configured);

    let summary_check = gtk::CheckButton::with_label(&app.t("rev-include-summary"));
    summary_check.set_active(true);
    summary_check.set_can_focus(false);

    ctrl_row.pack_start(&harness_combo, false, false, 0);
    ctrl_row.pack_start(&auto_pub_check, false, false, 4);
    ctrl_row.pack_end(&summary_check, false, false, 0);

    // ---- Extra instructions ----
    let extra_entry = gtk::Entry::new();
    extra_entry.set_placeholder_text(Some(&app.t("rev-extra-placeholder")));

    // ---- Action buttons ----
    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let run_btn = gtk::Button::with_label(&app.t("rev-run-btn"));
    add_class(&run_btn, "glc-primary");
    run_btn.set_can_focus(false);
    run_btn.set_sensitive(false);

    let interactive_btn = gtk::Button::with_label(&app.t("rev-interactive-btn"));
    add_class(&interactive_btn, "glc-btn-sm");
    interactive_btn.set_can_focus(false);
    interactive_btn.set_sensitive(false);

    let reload_json_btn = gtk::Button::with_label(&app.t("rev-load-file"));
    add_class(&reload_json_btn, "glc-btn-sm");
    reload_json_btn.set_can_focus(false);

    let publish_btn = gtk::Button::with_label(&app.t("rev-publish-btn"));
    add_class(&publish_btn, "glc-primary");
    publish_btn.set_can_focus(false);
    publish_btn.set_sensitive(false);

    // Sends the checked findings to an agent chat for a fix.
    let fix_menu = gtk::Menu::new();
    add_class(&fix_menu, "glc-context-menu");
    fix_menu.set_reserve_toggle_size(false);
    let fix_btn = gtk::Button::with_label(&app.t("rev-fix-btn"));
    add_class(&fix_btn, "glc-btn-sm");
    fix_btn.set_can_focus(false);
    fix_btn.set_sensitive(false);

    let spinner = gtk::Spinner::new();
    let status_lbl = gtk::Label::new(Some("Loading diff…"));
    status_lbl.set_halign(gtk::Align::Start);
    status_lbl.set_ellipsize(pango::EllipsizeMode::End);
    add_class(&status_lbl, "glc-dim");

    btn_row.pack_start(&run_btn, false, false, 0);
    btn_row.pack_start(&interactive_btn, false, false, 0);
    btn_row.pack_start(&reload_json_btn, false, false, 0);
    btn_row.pack_start(&spinner, false, false, 4);
    btn_row.pack_start(&status_lbl, true, true, 2);
    btn_row.pack_end(&publish_btn, false, false, 0);
    btn_row.pack_end(&fix_btn, false, false, 0);

    // ---- Summary + findings container ----
    let summary_view = gtk::TextView::new();
    summary_view.set_wrap_mode(gtk::WrapMode::WordChar);
    summary_view.set_left_margin(8);
    summary_view.set_right_margin(8);
    summary_view.set_top_margin(6);
    summary_view.set_bottom_margin(6);
    let summary_sw = scrolled(&summary_view);
    summary_sw.set_size_request(-1, 86);
    add_class(&summary_sw, "glc-db-sql-frame");

    let findings_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    findings_box.set_margin_top(4);
    findings_box.set_margin_bottom(6);
    findings_box.set_margin_start(2);
    findings_box.set_margin_end(2);
    let findings_sw = scrolled(&findings_box);

    outer.pack_start(&hdr_card, false, false, 0);
    outer.pack_start(&ctrl_row, false, false, 0);
    outer.pack_start(&extra_entry, false, false, 0);
    outer.pack_start(&btn_row, false, false, 0);
    outer.pack_start(&summary_sw, false, false, 0);
    outer.pack_start(&findings_sw, true, true, 0);

    win.add(&outer);
    win.show_all();

    let state = Rc::new(RefCell::new(ReviewDialogState {
        target: target.clone(),
        review_id,
        diff_file_path,
        output_json_path,
        diff_text: String::new(),
        destinations: Vec::new(),
        report: AiReviewReport::default(),
        comment_checks: Vec::new(),
        running: false,
        publishing: false,
    }));

    // Helper: render parsed report into summary_view + findings_box
    let render_report = {
        let app_rc = Rc::clone(app);
        let state_rc = Rc::clone(&state);
        let summary_view = summary_view.clone();
        let findings_box = findings_box.clone();
        let publish_btn = publish_btn.clone();
        let fix_btn = fix_btn.clone();
        let status_lbl = status_lbl.clone();
        Rc::new(move |rep: AiReviewReport| {
            if let Some(buf) = summary_view.buffer() {
                buf.set_text(&rep.summary);
            }
            clear_box(&findings_box);
            let mut checks = Vec::new();

            if rep.comments.is_empty() {
                let l = gtk::Label::new(Some(&app_rc.t("rev-no-comments")));
                l.set_halign(gtk::Align::Start);
                l.set_margin_top(8);
                l.set_margin_start(6);
                add_class(&l, "glc-dim");
                findings_box.pack_start(&l, false, false, 0);
            } else {
                for c in &rep.comments {
                    let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    add_class(&card, "glc-card");

                    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let chk = gtk::CheckButton::new();
                    chk.set_active(true);
                    chk.set_can_focus(false);

                    let sev_pill = gtk::Label::new(Some(&c.severity.to_ascii_uppercase()));
                    add_class(&sev_pill, "glc-pill");
                    add_class(&sev_pill, severity_pill_class(&c.severity));
                    sev_pill.set_valign(gtk::Align::Center);

                    let loc_txt = match c.line {
                        Some(ln) if !c.path.is_empty() => format!("{}:{ln}", c.path),
                        _ if !c.path.is_empty() => c.path.clone(),
                        _ => "General".to_string(),
                    };
                    let loc_btn = gtk::Button::with_label(&loc_txt);
                    loc_btn.set_relief(gtk::ReliefStyle::None);
                    loc_btn.set_can_focus(false);
                    add_class(&loc_btn, "glc-btn-sm");
                    if !c.path.is_empty() {
                        let app_j = Rc::clone(&app_rc);
                        let rel = c.path.clone();
                        let line = c.line;
                        loc_btn.connect_clicked(move |_| {
                            app_j.open_file(&rel, line);
                        });
                    } else {
                        loc_btn.set_sensitive(false);
                    }

                    top.pack_start(&chk, false, false, 0);
                    top.pack_start(&sev_pill, false, false, 0);
                    top.pack_start(&loc_btn, false, false, 0);
                    card.pack_start(&top, false, false, 0);

                    let body_lbl = gtk::Label::new(Some(&c.body));
                    body_lbl.set_halign(gtk::Align::Start);
                    body_lbl.set_xalign(0.0);
                    body_lbl.set_line_wrap(true);
                    body_lbl.set_selectable(true);
                    card.pack_start(&body_lbl, false, false, 0);

                    if let Some(ref sug) = c.suggestion {
                        if !sug.trim().is_empty() {
                            let sug_lbl =
                                gtk::Label::new(Some(&format!("Suggested change:\n{sug}")));
                            sug_lbl.set_halign(gtk::Align::Start);
                            sug_lbl.set_xalign(0.0);
                            sug_lbl.set_line_wrap(true);
                            sug_lbl.set_selectable(true);
                            add_class(&sug_lbl, "glc-rc-preview");
                            card.pack_start(&sug_lbl, false, false, 2);
                        }
                    }

                    findings_box.pack_start(&card, false, false, 0);
                    checks.push((c.clone(), chk));
                }
            }
            findings_box.show_all();

            let count_str = rep.comments.len().to_string();
            status_lbl.set_text(&app_rc.t_args("rev-done", &[("count", &count_str)]));

            let has_content = !rep.summary.trim().is_empty() || !rep.comments.is_empty();
            {
                let mut st = state_rc.borrow_mut();
                st.report = rep;
                st.comment_checks = checks;
            }
            publish_btn.set_sensitive(gitlab_configured && has_content);
            fix_btn.set_sensitive(!state_rc.borrow().comment_checks.is_empty());
        })
    };
    {
        // Built when opened: the installed CLIs and the idle chats change meanwhile.
        let (app, state) = (Rc::clone(app), Rc::clone(&state));
        let menu = fix_menu.clone();
        let status = status_lbl.clone();
        fix_btn.connect_clicked(move |b| {
            fill_fix_menu(&app, &menu, &state, &status);
            menu.popup_at_widget(b, gdk::Gravity::SouthWest, gdk::Gravity::NorthWest, None);
        });
    }

    // Helper: publish selected comments & summary to GitLab asynchronously
    let do_publish = {
        let app_rc = Rc::clone(app);
        let state_rc = Rc::clone(&state);
        let dest_combo = dest_combo.clone();
        let summary_check = summary_check.clone();
        let summary_view = summary_view.clone();
        let publish_btn = publish_btn.clone();
        let spinner = spinner.clone();
        let status_lbl = status_lbl.clone();
        Rc::new(move || {
            if !gitlab_configured {
                status_lbl.set_text(&app_rc.t("rev-gitlab-missing"));
                return;
            }
            let (dest_opt, selected_comments) = {
                let mut st = state_rc.borrow_mut();
                if st.publishing {
                    return;
                }
                let idx = dest_combo
                    .active_id()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0);
                let dest = st.destinations.get(idx).cloned();
                let selected: Vec<AiReviewComment> = st
                    .comment_checks
                    .iter()
                    .filter(|(_, chk)| chk.is_active())
                    .map(|(c, _)| c.clone())
                    .collect();
                if dest.is_none() {
                    return;
                }
                st.publishing = true;
                (dest, selected)
            };

            let Some(dest) = dest_opt else { return };
            let summary_opt = if summary_check.is_active() {
                summary_view
                    .buffer()
                    .and_then(|b| b.text(&b.start_iter(), &b.end_iter(), false))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };

            publish_btn.set_sensitive(false);
            spinner.start();
            status_lbl.set_text("Publishing comments to GitLab…");

            let root_p = app_rc.state.borrow().workspace_root.clone();
            let gl_cfg = IntegrationsConfig::load(&root_p).gitlab;
            let client = GitLabClient::from_settings(&gl_cfg);

            let (tx, rx) = mpsc::channel::<(PublishDest, PublishReviewResult)>();
            thread::spawn(move || {
                let res = match &dest {
                    PublishDest::Mr { iid, diff_refs, .. } => client.publish_ai_review_to_mr(
                        *iid,
                        diff_refs.as_ref(),
                        summary_opt.as_deref(),
                        &selected_comments,
                    ),
                    PublishDest::Commit { sha, .. } => client.publish_ai_review_to_commit(
                        sha,
                        summary_opt.as_deref(),
                        &selected_comments,
                    ),
                };
                let _ = tx.send((dest, res));
            });

            let app_c = Rc::clone(&app_rc);
            let st_c = Rc::clone(&state_rc);
            let pub_b = publish_btn.clone();
            let spin = spinner.clone();
            let st_l = status_lbl.clone();
            glib::timeout_add_local(Duration::from_millis(60), move || match rx.try_recv() {
                Ok((dest, res)) => {
                    st_c.borrow_mut().publishing = false;
                    spin.stop();
                    pub_b.set_sensitive(true);
                    let total_notes = res.fallback_notes_posted + usize::from(res.summary_posted);
                    let inl = res.inline_posted.to_string();
                    let nts = total_notes.to_string();
                    let mut msg =
                        app_c.t_args("rev-published", &[("inline", &inl), ("notes", &nts)]);
                    if !res.errors.is_empty() {
                        msg.push_str(&format!("  (errors: {})", res.errors.join("; ")));
                    }
                    st_l.set_text(&msg);
                    app_c.set_status_notice(&msg);
                    if let PublishDest::Mr { iid, .. } = dest {
                        app_c
                            .panels
                            .integrations_panel
                            .refresh_mr_if_selected(&app_c, iid);
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    st_c.borrow_mut().publishing = false;
                    spin.stop();
                    pub_b.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            });
        })
    };

    // ---- Step A: Load commit/MR diff + GitLab destinations asynchronously ----
    {
        spinner.start();
        let target_bg = target.clone();
        let root_bg = root.clone();
        let gl_cfg = cfg.gitlab.clone();
        let (tx, rx) = mpsc::channel::<LoadedDiff>();
        thread::spawn(move || {
            let client = GitLabClient::from_settings(&gl_cfg);
            let has_gl = !gl_cfg.project_path.trim().is_empty() && client.has_token();
            let loaded = match target_bg {
                ReviewTarget::Commit { ref sha, .. } => {
                    let out = Command::new("git")
                        .arg("-C")
                        .arg(&root_bg)
                        .args(["show", "--no-color", "--unified=3", sha])
                        .output();
                    let linked_mrs = if has_gl {
                        client.find_mrs_for_commit(sha).unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    match out {
                        Ok(o) if o.status.success() => {
                            let diff_text = String::from_utf8_lossy(&o.stdout).into_owned();
                            let files_count = diff_text
                                .lines()
                                .filter(|l| l.starts_with("diff --git "))
                                .count();
                            LoadedDiff {
                                diff_text,
                                files_count,
                                diff_refs: None,
                                linked_mrs,
                                error: None,
                            }
                        }
                        Ok(o) => LoadedDiff {
                            diff_text: String::new(),
                            files_count: 0,
                            diff_refs: None,
                            linked_mrs,
                            error: Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                        },
                        Err(e) => LoadedDiff {
                            diff_text: String::new(),
                            files_count: 0,
                            diff_refs: None,
                            linked_mrs,
                            error: Some(e.to_string()),
                        },
                    }
                }
                ReviewTarget::MergeRequest { ref mr } => match client.get_mr_changes(mr.mr.iid) {
                    Ok((refs, files)) => {
                        let files_count = files.len();
                        let diff_text = format_mr_diff_files(&files);
                        LoadedDiff {
                            diff_text,
                            files_count,
                            diff_refs: Some(refs),
                            linked_mrs: Vec::new(),
                            error: None,
                        }
                    }
                    Err(gl_err) => {
                        // Local git fallback if GitLab API fails
                        let range = format!("{}...{}", mr.mr.target_branch, mr.mr.source_branch);
                        let out = Command::new("git")
                            .arg("-C")
                            .arg(&root_bg)
                            .args(["diff", "--no-color", "--unified=3", &range])
                            .output();
                        match out {
                            Ok(o) if o.status.success() => {
                                let diff_text = String::from_utf8_lossy(&o.stdout).into_owned();
                                let files_count = diff_text
                                    .lines()
                                    .filter(|l| l.starts_with("diff --git "))
                                    .count();
                                LoadedDiff {
                                    diff_text,
                                    files_count,
                                    diff_refs: None,
                                    linked_mrs: Vec::new(),
                                    error: None,
                                }
                            }
                            _ => LoadedDiff {
                                diff_text: String::new(),
                                files_count: 0,
                                diff_refs: None,
                                linked_mrs: Vec::new(),
                                error: Some(gl_err),
                            },
                        }
                    }
                },
            };
            let _ = tx.send(loaded);
        });

        let app_c = Rc::clone(app);
        let st_c = Rc::clone(&state);
        let dp = diff_pill.clone();
        let dc = dest_combo.clone();
        let rb = run_btn.clone();
        let ib = interactive_btn.clone();
        let spin = spinner.clone();
        let sl = status_lbl.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
            Ok(loaded) => {
                spin.stop();
                let mut st = st_c.borrow_mut();
                st.destinations.clear();
                let target_clone = st.target.clone();
                match &target_clone {
                    ReviewTarget::MergeRequest { mr } => {
                        st.destinations.push(PublishDest::Mr {
                            iid: mr.mr.iid,
                            label: format!("MR !{}: {}", mr.mr.iid, mr.mr.title),
                            diff_refs: loaded.diff_refs.clone(),
                        });
                    }
                    ReviewTarget::Commit { sha, short_sha, .. } => {
                        for m in &loaded.linked_mrs {
                            st.destinations.push(PublishDest::Mr {
                                iid: m.mr.iid,
                                label: format!("MR !{}: {} (linked)", m.mr.iid, m.mr.title),
                                diff_refs: None,
                            });
                        }
                        st.destinations.push(PublishDest::Commit {
                            sha: sha.clone(),
                            label: format!("{} ({short_sha})", app_c.t("rev-target-commit")),
                        });
                    }
                }
                dc.remove_all();
                for (i, d) in st.destinations.iter().enumerate() {
                    let lbl = match d {
                        PublishDest::Mr { label, .. } => label,
                        PublishDest::Commit { label, .. } => label,
                    };
                    dc.append(Some(&i.to_string()), lbl);
                }
                dc.set_active_id(Some("0"));

                if let Some(err) = loaded.error {
                    dp.set_text("Diff error");
                    set_class(&dp, "glc-pill-err", true);
                    sl.set_text(&err);
                } else {
                    let kb = loaded.diff_text.len() as f64 / 1024.0;
                    dp.set_text(&format!("{} file(s) · {kb:.1} KB", loaded.files_count));
                    set_class(&dp, "glc-pill-ok", true);
                    set_class(&dp, "glc-pill-muted", false);
                    sl.set_text("Ready — click Run AI Review or Open in Interactive Agent");
                    if let Some(parent) = st.diff_file_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::write(&st.diff_file_path, &loaded.diff_text);
                    st.diff_text = loaded.diff_text;
                    rb.set_sensitive(true);
                    ib.set_sensitive(true);
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                spin.stop();
                glib::ControlFlow::Break
            }
        });
    }

    // ---- Step B: Run automated AI review (`--print` / `-p` / `exec`) ----
    {
        let app_rc = Rc::clone(app);
        let state_rc = Rc::clone(&state);
        let harness_combo = harness_combo.clone();
        let extra_entry = extra_entry.clone();
        let auto_pub_check = auto_pub_check.clone();
        let run_btn_c = run_btn.clone();
        let spinner_c = spinner.clone();
        let status_lbl_c = status_lbl.clone();
        let render_rep = Rc::clone(&render_report);
        let do_pub = Rc::clone(&do_publish);
        run_btn.connect_clicked(move |_| {
            if !app_rc.require_trust("AI review") {
                return;
            }
            let harness = harness_combo
                .active_id()
                .and_then(|id| HarnessKind::from_binary_name(&id))
                .unwrap_or(HarnessKind::AntigravityCli);
            let (offline, bin_path, cwd) = {
                let wb = app_rc.state.borrow();
                let bin = wb
                    .ai_harnesses
                    .iter()
                    .find(|h| h.kind == harness)
                    .and_then(|h| h.installed_path.clone());
                (wb.ai_sessions.offline_mode, bin, wb.workspace_root.clone())
            };
            if offline {
                status_lbl_c.set_text(&app_rc.t("ai-offline-blocked"));
                return;
            }
            let Some(program) = bin_path else {
                let msg = app_rc.t_args("ai-not-installed-warn", &[("bin", harness.binary_name())]);
                status_lbl_c.set_text(&msg);
                return;
            };

            let (prompt, out_json_path) = {
                let mut st = state_rc.borrow_mut();
                if st.running {
                    return;
                }
                st.running = true;
                let target_lbl = target_label(&st.target);
                let rel_diff = st
                    .diff_file_path
                    .strip_prefix(&cwd)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| st.diff_file_path.to_string_lossy().into_owned());
                let rel_out = st
                    .output_json_path
                    .strip_prefix(&cwd)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| st.output_json_path.to_string_lossy().into_owned());
                let _ = std::fs::remove_file(&st.output_json_path);
                let prompt = build_ai_review_prompt(
                    &target_lbl,
                    &st.diff_text,
                    Some(&rel_diff),
                    extra_entry.text().as_str(),
                    Some(&rel_out),
                );
                (prompt, st.output_json_path.clone())
            };

            run_btn_c.set_sensitive(false);
            spinner_c.start();
            status_lbl_c.set_text(&format!(
                "{} ({})",
                app_rc.t("rev-running"),
                harness.display_name()
            ));

            let args = harness.print_review_args(&prompt);
            let auto_publish = auto_pub_check.is_active();
            let (tx, rx) = mpsc::channel::<Result<AiReviewReport, String>>();
            thread::spawn(move || {
                let out = Command::new(&program)
                    .args(&args)
                    .current_dir(&cwd)
                    .output();
                let res = match out {
                    Ok(o) => {
                        if let Ok(file_json) = std::fs::read_to_string(&out_json_path) {
                            let parsed = parse_ai_review_report(&file_json);
                            if !parsed.summary.is_empty() || !parsed.comments.is_empty() {
                                Ok(parsed)
                            } else {
                                let stdout = String::from_utf8_lossy(&o.stdout);
                                Ok(parse_ai_review_report(&stdout))
                            }
                        } else if o.status.success() {
                            let stdout = String::from_utf8_lossy(&o.stdout);
                            Ok(parse_ai_review_report(&stdout))
                        } else {
                            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                            let out_s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                            Err(if !err.is_empty() { err } else { out_s })
                        }
                    }
                    Err(e) => Err(format!("Failed to spawn {program}: {e}")),
                };
                let _ = tx.send(res);
            });

            let st_c = Rc::clone(&state_rc);
            let rb_c = run_btn_c.clone();
            let spin = spinner_c.clone();
            let sl_c = status_lbl_c.clone();
            let render_c = Rc::clone(&render_rep);
            let pub_c = Rc::clone(&do_pub);
            let auto_flag = Cell::new(auto_publish);
            glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                Ok(Ok(rep)) => {
                    st_c.borrow_mut().running = false;
                    spin.stop();
                    rb_c.set_sensitive(true);
                    render_c(rep);
                    if auto_flag.get() {
                        pub_c();
                    }
                    glib::ControlFlow::Break
                }
                Ok(Err(e)) => {
                    st_c.borrow_mut().running = false;
                    spin.stop();
                    rb_c.set_sensitive(true);
                    sl_c.set_text(&format!("AI Review error: {e}"));
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    st_c.borrow_mut().running = false;
                    spin.stop();
                    rb_c.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            });
        });
    }

    // ---- Step C: Open in Interactive Agent PTY tab ----
    {
        let app_rc = Rc::clone(app);
        let state_rc = Rc::clone(&state);
        let harness_combo = harness_combo.clone();
        let extra_entry = extra_entry.clone();
        let status_lbl_c = status_lbl.clone();
        interactive_btn.connect_clicked(move |_| {
            let harness = harness_combo
                .active_id()
                .and_then(|id| HarnessKind::from_binary_name(&id))
                .unwrap_or(HarnessKind::AntigravityCli);
            let (offline, bin_path, cwd) = {
                let wb = app_rc.state.borrow();
                let bin = wb
                    .ai_harnesses
                    .iter()
                    .find(|h| h.kind == harness)
                    .and_then(|h| h.installed_path.clone());
                (wb.ai_sessions.offline_mode, bin, wb.workspace_root.clone())
            };
            if offline {
                status_lbl_c.set_text(&app_rc.t("ai-offline-blocked"));
                return;
            }
            let Some(program) = bin_path else {
                let msg = app_rc.t_args("ai-not-installed-warn", &[("bin", harness.binary_name())]);
                status_lbl_c.set_text(&msg);
                return;
            };
            let (prompt, tab_title, rel_out) = {
                let st = state_rc.borrow();
                let target_lbl = target_label(&st.target);
                let rel_diff = st
                    .diff_file_path
                    .strip_prefix(&cwd)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| st.diff_file_path.to_string_lossy().into_owned());
                let rel_out = st
                    .output_json_path
                    .strip_prefix(&cwd)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| st.output_json_path.to_string_lossy().into_owned());
                let prompt = build_ai_review_prompt(
                    &target_lbl,
                    &st.diff_text,
                    Some(&rel_diff),
                    extra_entry.text().as_str(),
                    Some(&rel_out),
                );
                let title = format!("Review:{}", st.review_id);
                (prompt, title.chars().take(28).collect::<String>(), rel_out)
            };

            let args = harness.interactive_launch_args(&prompt);
            let mut env = BTreeMap::new();
            env.insert(
                "GLCODE_WORKSPACE".to_string(),
                cwd.to_string_lossy().into_owned(),
            );
            TerminalView::open_command_tab(&app_rc, &cwd, &program, args, env, &tab_title);
            status_lbl_c.set_text(&format!(
                "Launched interactive {} — when done, click Reload Review JSON ({rel_out})",
                harness.display_name()
            ));
        });
    }

    // ---- Step D: Reload JSON file produced by interactive agent ----
    {
        let state_rc = Rc::clone(&state);
        let status_lbl_c = status_lbl.clone();
        let render_rep = Rc::clone(&render_report);
        reload_json_btn.connect_clicked(move |_| {
            let path = state_rc.borrow().output_json_path.clone();
            match std::fs::read_to_string(&path) {
                Ok(raw) => {
                    let rep = parse_ai_review_report(&raw);
                    render_rep(rep);
                }
                Err(_) => {
                    status_lbl_c.set_text(&format!(
                        "Review JSON not created yet ({})",
                        path.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("review.json")
                    ));
                }
            }
        });
    }

    // ---- Step E: Publish button ----
    {
        let do_pub = Rc::clone(&do_publish);
        publish_btn.connect_clicked(move |_| do_pub());
    }
}
