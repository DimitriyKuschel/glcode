//! Rasterizes GLCode's clean-room SVG icon set (`crate::icons`) and embedded application icon
//! into HiDPI-aware Cairo surfaces and GDK pixbufs for GTK windows, toolbars, and desktop
//! integration (X11 `_NET_WM_ICON` + Wayland XDG hicolor icon / `.desktop` entry).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use gdk::prelude::GdkPixbufExt;
use gtk::gdk_pixbuf;
use gtk::prelude::*;

use crate::icons::IconId;

/// Embedded 512×512 PNG application icon (`GL <code>`).
pub(crate) const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/glcode-icon.png");

type IconKey = (IconId, String, i32, i32);

thread_local! {
    static CACHE: RefCell<HashMap<IconKey, Option<cairo::Surface>>> = RefCell::new(HashMap::new());
}

/// Rasterises `icon` at `px`×`px`, reusing pixels from the persistent icon cache when the SVG
/// source is unchanged.
fn render_pixbuf(icon: IconId, color: &str, px: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let svg = icon.svg(color);
    let key = super::icon_cache::svg_key(&svg, px);
    if let Some(pb) = super::icon_cache::lookup(key).and_then(|raw| raw.to_pixbuf()) {
        return Some(pb);
    }
    let pb = rasterize_svg(&svg, px)?;
    if let Some(raw) = super::icon_cache::RawIcon::from_pixbuf(&pb) {
        super::icon_cache::store(key, raw);
    }
    Some(pb)
}

/// Whether gdk-pixbuf can decode SVG. Every GLCode icon is an SVG, so without the loader
/// (shipped by `librsvg`) the UI renders no icons at all.
pub fn svg_icons_supported() -> bool {
    gdk_pixbuf::Pixbuf::formats()
        .iter()
        .any(|f| f.name().is_some_and(|n| n.as_str() == "svg"))
}

/// Prints a one-time hint when the SVG loader is missing instead of failing silently.
fn warn_missing_svg_loader() {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        eprintln!(
            "glcode: gdk-pixbuf has no SVG loader, so icons cannot be drawn. \
             Install librsvg (macOS: `brew install librsvg`; Debian/Ubuntu: `librsvg2-common`) \
             and run `glcode doctor` to verify."
        );
    });
}

fn rasterize_svg(svg: &str, px: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let Ok(loader) = gdk_pixbuf::PixbufLoader::with_type("svg") else {
        warn_missing_svg_loader();
        return None;
    };
    loader.set_size(px, px);
    loader.write(svg.as_bytes()).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

/// Decodes the embedded application PNG icon scaled cleanly to `px`×`px` physical pixels.
pub(crate) fn app_icon_pixbuf(px: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::with_type("png").ok()?;
    loader.set_size(px, px);
    loader.write(APP_ICON_PNG).ok()?;
    loader.close().ok()?;
    loader.pixbuf()
}

/// Returns a multi-resolution icon set (`16..256` px) for crisp window/dock/Alt+Tab rendering.
/// The PNG is decoded once per process (it was decoded six times for every window).
pub(crate) fn app_icon_list() -> Vec<gdk_pixbuf::Pixbuf> {
    thread_local! {
        static LIST: Vec<gdk_pixbuf::Pixbuf> = {
            match app_icon_pixbuf(256) {
                Some(full) => {
                    let mut list: Vec<gdk_pixbuf::Pixbuf> = [16, 32, 48, 64, 128]
                        .into_iter()
                        .filter_map(|px| full.scale_simple(px, px, gdk_pixbuf::InterpType::Hyper))
                        .collect();
                    list.push(full);
                    list
                }
                None => Vec::new(),
            }
        };
    }
    LIST.with(Clone::clone)
}

/// Builds a HiDPI-aware `gtk::Image` displaying the GLCode application icon at `size`×`size`
/// logical pixels.
pub(crate) fn app_logo_image(size: i32, scale: i32) -> gtk::Image {
    let size = scaled(size);
    let scale = scale.max(1);
    let surface =
        app_icon_pixbuf(size * scale).and_then(|pb| pb.create_surface(scale, None::<&gdk::Window>));
    match surface {
        Some(s) => gtk::Image::from_surface(Some(&s)),
        None => gtk::Image::new(),
    }
}

/// Registers the GLCode application icon for all GTK windows/dialogs and installs user-level
/// XDG desktop integration (`~/.local/share/icons/hicolor/.../glcode.png` + `glcode.desktop`)
/// so Wayland compositors (GNOME, KDE, etc.) also show the icon in the dock and Alt+Tab.
pub(crate) fn install_app_icon() {
    let list = app_icon_list();
    if !list.is_empty() {
        gtk::Window::set_default_icon_list(&list);
    }
    // File I/O only (compare/write the XDG icon and `.desktop` entry): keep it off the
    // startup path.
    let _ = std::thread::Builder::new()
        .name("glcode-xdg-icon".into())
        .spawn(ensure_xdg_desktop_icon);
}

fn ensure_xdg_desktop_icon() {
    let Some(data_dir) = dirs::data_local_dir() else {
        return;
    };
    let icon_512 = data_dir.join("icons/hicolor/512x512/apps/glcode.png");
    if let Some(parent) = icon_512.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let needs_write = std::fs::read(&icon_512)
        .map(|existing| existing.as_slice() != APP_ICON_PNG)
        .unwrap_or(true);
    if needs_write {
        let _ = std::fs::write(&icon_512, APP_ICON_PNG);
        // Also populate standard smaller hicolor sizes for themes that prefer exact pixel sizes.
        for sz in [128, 256] {
            let dir = data_dir.join(format!("icons/hicolor/{sz}x{sz}/apps"));
            if std::fs::create_dir_all(&dir).is_ok() {
                if let Some(pb) = app_icon_pixbuf(sz) {
                    let _ = pb.savev(dir.join("glcode.png"), "png", &[]);
                }
            }
        }
    }

    // Create or update a GLCode-managed `.desktop` entry so Wayland matches `app_id = "glcode"`.
    let apps_dir = data_dir.join("applications");
    let desktop_path = apps_dir.join("glcode.desktop");
    let Ok(running) = super::current_executable_path() else {
        return;
    };
    let existing = std::fs::read_to_string(&desktop_path).ok();
    if let Some(entry) = desktop_entry_update(existing.as_deref(), &running, &icon_512) {
        let _ = std::fs::create_dir_all(&apps_dir);
        // Atomic: a process that exits mid-write (`--startup-probe` quits after the first
        // frame) must not leave an empty file, which would count as the user's own.
        let _ = glcode_common::atomic_write(&desktop_path, entry.as_bytes());
    }
}

/// Marks a `.desktop` entry GLCode may rewrite; a file without it is the user's own.
const DESKTOP_ENTRY_MARKER: &str = "# Managed by GLCode";

/// The `.desktop` entry to write over `existing`, or `None` to leave the file as it is.
///
/// A managed entry keeps its `Exec=` line while the program it starts can be launched:
/// starting another build once (a debug build, a worktree, a copy in `/tmp`) must not take
/// the dock icon over, or the icon breaks when that build is deleted. `running` takes over
/// only a missing entry or one whose program is gone, and only if it can be launched itself.
fn desktop_entry_update(
    existing: Option<&str>,
    running: &std::path::Path,
    icon: &std::path::Path,
) -> Option<String> {
    if existing.is_some_and(|e| !e.contains(DESKTOP_ENTRY_MARKER)) {
        return None;
    }
    let kept = existing
        .and_then(desktop_exec_line)
        .filter(|exec| desktop_exec_program(exec).is_some_and(|p| launchable(&p)));
    let exec = match kept {
        Some(exec) => exec.to_string(),
        None if launchable(running) => format!("{} gui %F", shell_quote_desktop_exec(running)),
        None => return None,
    };
    let entry = format!(
        "[Desktop Entry]\n\
         {DESKTOP_ENTRY_MARKER}\n\
         Type=Application\n\
         Name=GLCode\n\
         Comment=Native Rust Polyglot Desktop IDE\n\
         Exec={exec}\n\
         Icon={}\n\
         Terminal=false\n\
         Categories=Development;IDE;\n\
         StartupWMClass=glcode\n\
         StartupNotify=true\n",
        icon.display()
    );
    (existing != Some(entry.as_str())).then_some(entry)
}

fn shell_quote_desktop_exec(exe: &std::path::Path) -> String {
    let s = exe.to_string_lossy();
    if s.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.into_owned()
    }
}

/// A program a launcher can start: an absolute path to an executable file, but not
/// `/proc/self/exe`, which `current_executable_path` falls back to when the running binary
/// has been deleted.
fn launchable(program: &std::path::Path) -> bool {
    program.is_absolute() && !program.starts_with("/proc") && glcode_common::is_executable(program)
}

/// The value of the `Exec=` line.
fn desktop_exec_line(entry: &str) -> Option<&str> {
    entry
        .lines()
        .find_map(|l| l.strip_prefix("Exec="))
        .map(str::trim)
}

/// The program at the start of an `Exec=` value, read back the way
/// [`shell_quote_desktop_exec`] writes it.
fn desktop_exec_program(exec: &str) -> Option<std::path::PathBuf> {
    let program = match exec.strip_prefix('"') {
        Some(quoted) => {
            let mut out = String::new();
            let mut chars = quoted.chars();
            loop {
                match chars.next()? {
                    '"' => break out,
                    '\\' => out.push(chars.next()?),
                    c => out.push(c),
                }
            }
        }
        None => exec.split_whitespace().next()?.to_string(),
    };
    (!program.is_empty()).then(|| program.into())
}

thread_local! {
    /// The interface scale (`ui_scale`) that icons are drawn at.
    static UI_SCALE: Cell<f64> = const { Cell::new(1.0) };
}

/// Draws icons made from now on at `scale` times their size; see [`style::ui_scale`].
///
/// [`style::ui_scale`]: super::style::ui_scale
pub(crate) fn set_ui_scale(scale: f64) {
    UI_SCALE.with(|s| s.set(scale));
}

/// `size` logical pixels at the interface scale.
pub(crate) fn scaled(size: i32) -> i32 {
    (f64::from(size) * UI_SCALE.with(Cell::get)).round() as i32
}

/// Returns a surface for an icon of `size`×`size` logical pixels at the interface scale,
/// rendered at `scale`× device resolution.
pub(crate) fn icon_surface(
    icon: IconId,
    color: &str,
    size: i32,
    scale: i32,
) -> Option<cairo::Surface> {
    let size = scaled(size);
    let scale = scale.max(1);
    let key = (icon, color.to_string(), size, scale);
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&key) {
            return hit.clone();
        }
        let surface = render_pixbuf(icon, color, size * scale)
            .and_then(|pb| pb.create_surface(scale, None::<&gdk::Window>));
        cache.borrow_mut().insert(key, surface.clone());
        surface
    })
}

/// Builds a `gtk::Image` for `icon` tinted with `color`.
pub(crate) fn icon_image(icon: IconId, color: &str, size: i32, scale: i32) -> gtk::Image {
    match icon_surface(icon, color, size, scale) {
        Some(surface) => gtk::Image::from_surface(Some(&surface)),
        None => gtk::Image::new(),
    }
}

/// Replaces the image shown by `image` in place (used when the theme changes).
pub(crate) fn set_icon(image: &gtk::Image, icon: IconId, color: &str, size: i32, scale: i32) {
    if let Some(surface) = icon_surface(icon, color, size, scale) {
        image.set_from_surface(Some(&surface));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn program_of(entry: &str) -> Option<PathBuf> {
        desktop_exec_line(entry).and_then(desktop_exec_program)
    }

    /// An executable file at `path`.
    #[cfg(unix)]
    fn fake_binary(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn desktop_entry_keeps_launching_the_build_it_names() {
        let dir = std::env::temp_dir().join(format!("glcode-desktop-entry-{}", std::process::id()));
        let usual = dir.join("my builds/target/release/glcode");
        let other = dir.join("glcode-test/debug/glcode");
        fake_binary(&usual);
        fake_binary(&other);
        let icon = Path::new("/icons/glcode.png");

        // No entry yet: the running build gets it.
        let first = desktop_entry_update(None, &usual, icon).unwrap();
        assert!(
            first.contains("Exec=\"") && first.contains("my builds"),
            "{first}"
        );
        assert_eq!(program_of(&first).as_deref(), Some(usual.as_path()));
        // The same build again changes nothing.
        assert_eq!(desktop_entry_update(Some(&first), &usual, icon), None);

        // Another build started once does not take the entry over while the usual one exists.
        assert_eq!(desktop_entry_update(Some(&first), &other, icon), None);
        // Other lines are still kept up to date, with the same command.
        let moved_icon = desktop_entry_update(Some(&first), &other, Path::new("/new/icon.png"));
        let moved_icon = moved_icon.unwrap();
        assert!(moved_icon.contains("Icon=/new/icon.png"));
        assert_eq!(program_of(&moved_icon).as_deref(), Some(usual.as_path()));

        // A command that starts the build through a wrapper is kept as it is.
        let wrapped = first.replace("Exec=", "Exec=/usr/bin/env GDK_BACKEND=x11 ");
        assert_eq!(desktop_entry_update(Some(&wrapped), &other, icon), None);

        // Once its binary is gone, or can no longer be executed, the running build takes over.
        std::fs::remove_file(&usual).unwrap();
        let taken = desktop_entry_update(Some(&first), &other, icon).unwrap();
        assert_eq!(program_of(&taken).as_deref(), Some(other.as_path()));
        std::fs::write(&usual, b"").unwrap();
        let taken = desktop_entry_update(Some(&first), &other, icon).unwrap();
        assert_eq!(program_of(&taken).as_deref(), Some(other.as_path()));

        // A deleted running binary (`/proc/self/exe`) never ends up in the entry, and an entry
        // that has it is repaired by the next real build.
        let proc_exe = Path::new("/proc/self/exe");
        assert_eq!(desktop_entry_update(None, proc_exe, icon), None);
        assert_eq!(desktop_entry_update(Some(&first), proc_exe, icon), None);
        let stuck = first.replace(&shell_quote_desktop_exec(&usual), "/proc/self/exe");
        let repaired = desktop_entry_update(Some(&stuck), &other, icon).unwrap();
        assert_eq!(program_of(&repaired).as_deref(), Some(other.as_path()));

        // A file without the marker is the user's own.
        let own = "[Desktop Entry]\nExec=/opt/glcode/glcode gui %F\n";
        assert_eq!(desktop_entry_update(Some(own), &other, icon), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exec_program_is_read_back_as_written() {
        for path in [
            "/usr/bin/glcode",
            "/home/a b/glcode",
            "/tmp/say \"hi\"\\/glcode",
        ] {
            let entry = format!(
                "Name=GLCode\nExec={} gui %F\n",
                shell_quote_desktop_exec(Path::new(path))
            );
            assert_eq!(
                program_of(&entry).as_deref(),
                Some(Path::new(path)),
                "{entry}"
            );
        }
        assert_eq!(program_of("Name=GLCode\n"), None);
        assert_eq!(program_of("Exec=\"/unterminated gui\n"), None);
        assert!(!launchable(Path::new("glcode")));
        assert!(!launchable(Path::new("/")));
    }
}
