//! Backend-independent interpretation of GTK scroll events.
//!
//! Custom-drawn widgets scroll in "notches": one discrete wheel step. X11 and Wayland report
//! smooth (touchpad) deltas already scaled to notches, but GTK's Quartz backend reports
//! `-[NSEvent scrollingDeltaX/Y]`, which are pixels (tens per event, plus momentum). Treating those
//! pixels as notches made a light trackpad swipe jump dozens to hundreds of lines on macOS.

use gtk::gdk;

/// Scroll amount `(dx, dy)` in notches.
///
/// `notch_px` is how many pixels one notch moves along each axis in the calling widget; it is
/// used to convert pixel-precise deltas (macOS trackpads and Magic Mouse) into notches.
pub(crate) fn notches(ev: &gdk::EventScroll, notch_px: (f64, f64)) -> (f64, f64) {
    match ev.direction() {
        gdk::ScrollDirection::Up => (0.0, -1.0),
        gdk::ScrollDirection::Down => (0.0, 1.0),
        gdk::ScrollDirection::Left => (-1.0, 0.0),
        gdk::ScrollDirection::Right => (1.0, 0.0),
        _ => smooth_to_notches(ev.delta(), notch_px, SMOOTH_DELTAS_ARE_PIXELS),
    }
}

/// Whether smooth deltas from this platform's GDK backend are in pixels.
const SMOOTH_DELTAS_ARE_PIXELS: bool = cfg!(target_os = "macos");

fn smooth_to_notches(delta: (f64, f64), notch_px: (f64, f64), pixels: bool) -> (f64, f64) {
    if !pixels {
        return delta;
    }
    (delta.0 / notch_px.0.max(1.0), delta.1 / notch_px.1.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::smooth_to_notches;

    #[test]
    fn notch_scaled_deltas_pass_through() {
        assert_eq!(
            smooth_to_notches((0.5, -1.25), (48.0, 54.0), false),
            (0.5, -1.25)
        );
    }

    #[test]
    fn pixel_deltas_are_converted_to_notches() {
        // A 54 px trackpad step in an editor whose notch is 3 lines of 18 px is one notch.
        let (dx, dy) = smooth_to_notches((24.0, 54.0), (48.0, 54.0), true);
        assert!((dx - 0.5).abs() < 1e-9);
        assert!((dy - 1.0).abs() < 1e-9);
    }

    #[test]
    fn degenerate_notch_size_does_not_divide_by_zero() {
        let (dx, dy) = smooth_to_notches((10.0, 10.0), (0.0, 0.0), true);
        assert!(dx.is_finite() && dy.is_finite());
    }
}
