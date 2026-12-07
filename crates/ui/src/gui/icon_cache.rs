//! Persistent raster cache for the SVG icon set.
//!
//! Rasterising an icon through librsvg costs about a millisecond (the first one ~15 ms), and
//! the IDE window needs ~100 of them before its first frame. The pixels are therefore kept in
//! `<data dir>/icon-cache.bin`, read on a background thread as the process starts, and keyed by
//! a hash of the exact SVG source plus the pixel size, so a changed icon, colour or theme
//! simply misses and is rendered again. Only entries used in a session are written back, which
//! keeps the file small without any versioning.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread::JoinHandle;

use gtk::gdk_pixbuf;
use gtk::glib;

const MAGIC: &[u8; 8] = b"GLCICN01";
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// (FNV-1a hash of the SVG source, size in device pixels).
pub(crate) type Key = (u64, i32);

#[derive(Clone)]
pub(crate) struct RawIcon {
    width: i32,
    height: i32,
    stride: i32,
    alpha: bool,
    data: Vec<u8>,
}

impl RawIcon {
    pub(crate) fn from_pixbuf(pb: &gdk_pixbuf::Pixbuf) -> Option<Self> {
        if pb.bits_per_sample() != 8 || pb.n_channels() != if pb.has_alpha() { 4 } else { 3 } {
            return None;
        }
        Some(Self {
            width: pb.width(),
            height: pb.height(),
            stride: pb.rowstride(),
            alpha: pb.has_alpha(),
            data: pb.read_pixel_bytes().to_vec(),
        })
    }

    pub(crate) fn to_pixbuf(&self) -> Option<gdk_pixbuf::Pixbuf> {
        if !self.is_consistent() {
            return None;
        }
        Some(gdk_pixbuf::Pixbuf::from_bytes(
            &glib::Bytes::from(&self.data[..]),
            gdk_pixbuf::Colorspace::Rgb,
            self.alpha,
            8,
            self.width,
            self.height,
            self.stride,
        ))
    }

    fn is_consistent(&self) -> bool {
        let channels = if self.alpha { 4 } else { 3 };
        self.width > 0
            && self.height > 0
            && self.width <= 4096
            && self.height <= 4096
            && self.stride >= self.width * channels
            && self.data.len() >= (self.stride * (self.height - 1) + self.width * channels) as usize
    }
}

pub(crate) fn svg_key(svg: &str, px: i32) -> Key {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in svg.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h, px)
}

fn cache_path() -> Option<PathBuf> {
    glcode_common::paths::data_file("icon-cache.bin")
}

static PREFETCH: Mutex<Option<JoinHandle<HashMap<Key, RawIcon>>>> = Mutex::new(None);

#[derive(Default)]
struct State {
    loaded: bool,
    disk: HashMap<Key, RawIcon>,
    used: HashMap<Key, RawIcon>,
    dirty: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Starts reading the cache file on a background thread (call first thing at startup).
pub(crate) fn prefetch() {
    let Ok(mut slot) = PREFETCH.lock() else {
        return;
    };
    if slot.is_none() {
        *slot = std::thread::Builder::new()
            .name("glcode-icon-cache".into())
            .spawn(|| cache_path().map(|p| read_file(&p)).unwrap_or_default())
            .ok();
    }
}

fn ensure_loaded(state: &mut State) {
    if state.loaded {
        return;
    }
    state.loaded = true;
    let handle = PREFETCH.lock().ok().and_then(|mut s| s.take());
    state.disk = match handle {
        Some(h) => h.join().unwrap_or_default(),
        None => cache_path().map(|p| read_file(&p)).unwrap_or_default(),
    };
}

/// Pixels cached for `key`, if any.
pub(crate) fn lookup(key: Key) -> Option<RawIcon> {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        ensure_loaded(&mut s);
        let raw = s.disk.remove(&key).or_else(|| s.used.get(&key).cloned())?;
        s.used.insert(key, raw.clone());
        Some(raw)
    })
}

/// Records freshly rendered pixels (written by the next [`persist_if_dirty`]).
pub(crate) fn store(key: Key, raw: RawIcon) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.used.insert(key, raw);
        s.dirty = true;
    });
}

fn take_dirty() -> Option<(PathBuf, HashMap<Key, RawIcon>)> {
    let entries = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if !s.dirty {
            return None;
        }
        s.dirty = false;
        Some(s.used.clone())
    })?;
    Some((cache_path()?, entries))
}

/// Writes the icons used in this session when new ones were rendered (on a background thread).
pub(crate) fn persist_if_dirty() {
    if let Some((path, entries)) = take_dirty() {
        let _ = std::thread::Builder::new()
            .name("glcode-icon-cache-save".into())
            .spawn(move || {
                let _ = glcode_common::atomic_write(&path, &serialize(&entries));
            });
    }
}

/// Like [`persist_if_dirty`], but on the calling thread (when the process is about to exit).
pub(crate) fn persist_now() {
    if let Some((path, entries)) = take_dirty() {
        let _ = glcode_common::atomic_write(&path, &serialize(&entries));
    }
}

fn serialize(entries: &HashMap<Key, RawIcon>) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(16 + entries.values().map(|r| r.data.len() + 32).sum::<usize>());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for ((hash, px), raw) in entries {
        out.extend_from_slice(&hash.to_le_bytes());
        for v in [*px, raw.width, raw.height, raw.stride] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.push(u8::from(raw.alpha));
        out.extend_from_slice(&(raw.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&raw.data);
    }
    out
}

fn read_file(path: &std::path::Path) -> HashMap<Key, RawIcon> {
    match std::fs::metadata(path) {
        Ok(m) if m.len() <= MAX_FILE_BYTES => {}
        _ => return HashMap::new(),
    }
    std::fs::read(path)
        .ok()
        .and_then(|bytes| parse(&bytes))
        .unwrap_or_default()
}

fn parse(bytes: &[u8]) -> Option<HashMap<Key, RawIcon>> {
    let mut pos = 0usize;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = bytes.get(pos..pos.checked_add(n)?)?;
        pos += n;
        Some(s)
    };
    if take(8)? != MAGIC {
        return None;
    }
    let count = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    let mut map = HashMap::with_capacity(count.min(4096));
    for _ in 0..count {
        let hash = u64::from_le_bytes(take(8)?.try_into().ok()?);
        let mut ints = [0i32; 4];
        for v in &mut ints {
            *v = i32::from_le_bytes(take(4)?.try_into().ok()?);
        }
        let alpha = take(1)?[0] != 0;
        let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        let data = take(len)?.to_vec();
        let raw = RawIcon {
            width: ints[1],
            height: ints[2],
            stride: ints[3],
            alpha,
            data,
        };
        if raw.is_consistent() {
            map.insert((hash, ints[0]), raw);
        }
    }
    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(w: i32) -> RawIcon {
        RawIcon {
            width: w,
            height: 2,
            stride: w * 4,
            alpha: true,
            data: vec![7; (w * 4 * 2) as usize],
        }
    }

    #[test]
    fn round_trips_and_rejects_corrupt_files() {
        let mut m = HashMap::new();
        m.insert(svg_key("<svg/>", 16), raw(3));
        m.insert(svg_key("<svg a/>", 32), raw(5));
        let bytes = serialize(&m);
        let back = parse(&bytes).expect("parses");
        assert_eq!(back.len(), 2);
        assert_eq!(back[&svg_key("<svg a/>", 32)].data, raw(5).data);
        // Truncated or foreign data is ignored, never a panic.
        assert!(parse(&bytes[..bytes.len() - 3]).is_none());
        assert!(parse(b"nonsense").is_none());
        let mut bad = m.clone();
        bad.get_mut(&svg_key("<svg/>", 16)).unwrap().stride = 1;
        assert_eq!(parse(&serialize(&bad)).unwrap().len(), 1);
    }

    #[test]
    fn key_depends_on_source_and_size() {
        assert_ne!(
            svg_key("<svg fill='#fff'/>", 16),
            svg_key("<svg fill='#000'/>", 16)
        );
        assert_ne!(svg_key("<svg/>", 16), svg_key("<svg/>", 32));
    }
}
