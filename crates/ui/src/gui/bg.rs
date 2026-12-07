//! Running blocking work off the GTK main thread.
//!
//! Network git operations, CLI database queries, test runs and recursive copies used to run
//! inline in GTK callbacks (often after pumping `gtk::main_iteration()`, which re-enters event
//! handlers), freezing the whole IDE for their duration. [`run`] executes the work on GIO's
//! blocking thread pool and delivers the result back on the main loop, without polling.

use std::rc::Rc;

use super::App;

/// Runs `work` on a worker thread, then `done(app, result)` on the GTK main thread.
///
/// `work` must not touch GTK or `App` state (it is `Send`); capture clones of what it needs
/// (a `GitRepo`, a command spec, paths). A panic in `work` is reported in the status bar
/// instead of being lost.
pub(crate) fn run<T, W, D>(app: &Rc<App>, work: W, done: D)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    D: FnOnce(&Rc<App>, T) + 'static,
{
    let app = Rc::clone(app);
    glib::MainContext::default().spawn_local(async move {
        match gio::spawn_blocking(work).await {
            Ok(value) => done(&app, value),
            Err(_) => {
                let msg = app.t("bg-task-failed");
                app.set_status_notice(&msg);
            }
        }
    });
}
