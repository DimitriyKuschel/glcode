//! Rasterizes GLCode's clean-room SVG icon set (`crate::icons`) and embedded application icon
//! into HiDPI-aware Cairo surfaces and GDK pixbufs for GTK windows, toolbars, and desktop
//! integration (X11 `_NET_WM_ICON` + Wayland XDG hicolor icon / `.desktop` entry).

use std::cell::RefCell;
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
    let should_write_desktop = match std::fs::read_to_string(&desktop_path) {
        Ok(existing) => existing.contains("# Managed by GLCode"),
        Err(_) => true,
    };
    if should_write_desktop {
        if let Ok(exe) = super::current_executable_path() {
            let _ = std::fs::create_dir_all(&apps_dir);
            let exec_cmd = shell_quote_desktop_exec(&exe);
            let entry = format!(
                "[Desktop Entry]\n\
                 # Managed by GLCode\n\
                 Type=Application\n\
                 Name=GLCode\n\
                 Comment=Native Rust Polyglot Desktop IDE\n\
                 Exec={exec_cmd} gui %F\n\
                 Icon={}\n\
                 Terminal=false\n\
                 Categories=Development;IDE;\n\
                 StartupWMClass=glcode\n\
                 StartupNotify=true\n",
                icon_512.display()
            );
            let _ = std::fs::write(&desktop_path, entry);
        }
    }
}

fn shell_quote_desktop_exec(exe: &std::path::Path) -> String {
    let s = exe.to_string_lossy();
    if s.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.into_owned()
    }
}

/// Returns a `size`×`size` logical-pixel surface rendered at `scale`× device resolution.
pub(crate) fn icon_surface(
    icon: IconId,
    color: &str,
    size: i32,
    scale: i32,
) -> Option<cairo::Surface> {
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
