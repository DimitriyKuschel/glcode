//! Small in-window name prompt (New File / New Directory / Rename): a compact popup with a
//! title, context hint, entry and inline validation error. Enter accepts, Esc or a click
//! outside cancels. The accept callback returns `Err(message)` to keep the prompt open.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use super::assets::set_icon;
use super::style::add_class;
use super::App;
use crate::icons::IconId;

type AcceptFn = Box<dyn Fn(&str) -> Result<(), String>>;

pub(crate) struct PromptPopup {
    pub scrim: gtk::EventBox,
    pub popup: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    context: gtk::Label,
    entry: gtk::Entry,
    error: gtk::Label,
    on_accept: RefCell<Option<AcceptFn>>,
}

/// What to show in the prompt.
pub(crate) struct PromptSpec<'a> {
    pub icon: IconId,
    pub icon_color: String,
    pub title: &'a str,
    pub context: &'a str,
    pub placeholder: &'a str,
    pub initial: &'a str,
    /// Character range to pre-select (e.g. the file stem without its extension).
    pub select: Option<(i32, i32)>,
}

impl PromptPopup {
    pub fn new() -> Self {
        // Transparent full-window catcher: a click anywhere outside the popup cancels it.
        let scrim = gtk::EventBox::new();
        scrim.set_visible_window(false);
        scrim.set_no_show_all(true);

        let popup = gtk::Box::new(gtk::Orientation::Vertical, 6);
        add_class(&popup, "glc-popup");
        add_class(&popup, "glc-prompt");
        popup.set_halign(gtk::Align::Center);
        popup.set_valign(gtk::Align::Start);
        popup.set_margin_top(110);
        popup.set_size_request(440, -1);
        popup.set_no_show_all(true);

        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        head.set_margin_start(14);
        head.set_margin_end(14);
        head.set_margin_top(10);
        let icon = gtk::Image::new();
        let title = gtk::Label::new(None);
        add_class(&title, "glc-prompt-title");
        let context = gtk::Label::new(None);
        add_class(&context, "glc-muted");
        add_class(&context, "glc-small");
        context.set_ellipsize(pango::EllipsizeMode::Start);
        context.set_halign(gtk::Align::End);
        head.pack_start(&icon, false, false, 0);
        head.pack_start(&title, false, false, 0);
        head.pack_end(&context, true, true, 0);

        let entry = gtk::Entry::new();
        add_class(&entry, "glc-prompt-entry");
        entry.set_margin_start(12);
        entry.set_margin_end(12);
        entry.set_activates_default(false);

        let error = gtk::Label::new(None);
        add_class(&error, "glc-prompt-error");
        error.set_halign(gtk::Align::Start);
        error.set_line_wrap(true);
        error.set_margin_start(14);
        error.set_margin_end(14);
        error.set_no_show_all(true);

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_size_request(-1, 6);

        popup.pack_start(&head, false, false, 0);
        popup.pack_start(&entry, false, false, 0);
        popup.pack_start(&error, false, false, 0);
        popup.pack_start(&spacer, false, false, 0);

        Self {
            scrim,
            popup,
            icon,
            title,
            context,
            entry,
            error,
            on_accept: RefCell::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        self.popup.is_visible()
    }

    fn show_error(&self, msg: &str) {
        self.error.set_text(msg);
        self.error.set_visible(!msg.is_empty());
    }
}

/// Opens the prompt; `on_accept` receives the entered text.
pub(crate) fn open(
    app: &Rc<App>,
    spec: PromptSpec,
    on_accept: impl Fn(&str) -> Result<(), String> + 'static,
) {
    let p = &app.prompt;
    set_icon(
        &p.icon,
        spec.icon,
        &spec.icon_color,
        16,
        p.popup.scale_factor(),
    );
    p.title.set_text(spec.title);
    p.context.set_text(spec.context);
    p.entry.set_placeholder_text(Some(spec.placeholder));
    p.entry.set_text(spec.initial);
    p.show_error("");
    *p.on_accept.borrow_mut() = Some(Box::new(on_accept));
    p.scrim.show();
    p.popup.foreach(|child| {
        if child != p.error.upcast_ref::<gtk::Widget>() {
            child.show_all();
        }
    });
    p.popup.show();
    p.entry.grab_focus();
    match spec.select {
        Some((start, end)) => p.entry.select_region(start, end),
        None => p.entry.set_position(-1),
    }
}

pub(crate) fn close(app: &App) {
    let p = &app.prompt;
    if !p.is_open() {
        return;
    }
    p.popup.hide();
    p.scrim.hide();
    p.on_accept.borrow_mut().take();
    app.panels.project_tree.grab_focus();
}

fn accept(app: &Rc<App>) {
    let text = app.prompt.entry.text().to_string();
    // Take the callback out so it may freely re-enter the UI (refresh tree, open files…).
    let Some(cb) = app.prompt.on_accept.borrow_mut().take() else {
        return;
    };
    match cb(&text) {
        Ok(()) => {
            app.prompt.popup.hide();
            app.prompt.scrim.hide();
        }
        Err(msg) => {
            app.prompt.show_error(&msg);
            *app.prompt.on_accept.borrow_mut() = Some(cb);
        }
    }
}

pub(crate) fn connect(app: &Rc<App>) {
    let p = &app.prompt;
    {
        let app = Rc::clone(app);
        p.scrim.connect_button_press_event(move |_, _| {
            close(&app);
            glib::Propagation::Stop
        });
    }
    {
        let app = Rc::clone(app);
        p.entry.connect_activate(move |_| accept(&app));
    }
    {
        let app = Rc::clone(app);
        p.entry.connect_changed(move |_| app.prompt.show_error(""));
    }
    {
        let app = Rc::clone(app);
        p.entry.connect_key_press_event(move |_, ev| {
            if ev.keyval() == gdk::keys::constants::Escape {
                close(&app);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
}
