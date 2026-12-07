//! O(1)-memory lazy-window viewer for multi-gigabyte read-only files and
//! 16-byte-per-row Hex + ASCII formatter.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default threshold above which files open in read-only lazy large-file mode (10 MiB).
pub const DEFAULT_LARGE_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;

const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Metadata summary attached to an `EditorDocument` opened in large-file mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeFileInfo {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub threshold_bytes: u64,
}

/// One lazily loaded text window returned by `LargeFileViewer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeFileWindow {
    pub start_offset: u64,
    pub end_offset: u64,
    pub total_bytes: u64,
    pub start_line: Option<usize>,
    pub content: String,
    pub lines: Vec<String>,
    pub is_eof: bool,
}

/// Read-only streaming viewer using `File` + `Seek` to inspect windows of arbitrarily
/// large files (100 MB, 1 GB+) in bounded O(window) memory.
#[derive(Debug, Clone)]
pub struct LargeFileViewer {
    path: PathBuf,
    size_bytes: u64,
    read_only: bool,
}

impl LargeFileViewer {
    /// Opens `path` by inspecting filesystem metadata only (never loads file contents into RAM).
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let meta = fs::metadata(&path)?;
        Ok(Self {
            path,
            size_bytes: meta.len(),
            read_only: true,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len_bytes(&self) -> u64 {
        self.size_bytes
    }

    pub fn is_empty(&self) -> bool {
        self.size_bytes == 0
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Reads at most `max_bytes` raw bytes starting at byte `offset` using `File::seek`.
    pub fn read_byte_window(&self, offset: u64, max_bytes: usize) -> io::Result<Vec<u8>> {
        if offset >= self.size_bytes || max_bytes == 0 {
            return Ok(Vec::new());
        }
        let to_read = ((self.size_bytes - offset).min(max_bytes as u64)) as usize;
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(offset))?;

        let mut buf = vec![0u8; to_read];
        let mut filled = 0usize;
        while filled < to_read {
            let n = file.read(&mut buf[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }

    /// Reads up to `max_bytes` starting at `offset` and decodes cleanly into UTF-8 text & lines.
    pub fn read_text_window(&self, offset: u64, max_bytes: usize) -> io::Result<LargeFileWindow> {
        let bytes = self.read_byte_window(offset, max_bytes)?;
        let end_offset = offset + bytes.len() as u64;
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();
        Ok(LargeFileWindow {
            start_offset: offset,
            end_offset,
            total_bytes: self.size_bytes,
            start_line: None,
            content,
            lines,
            is_eof: end_offset >= self.size_bytes,
        })
    }

    /// Seeks to `start_offset` and reads up to `max_lines` lines (capped at `max_bytes`),
    /// returning exact byte boundaries so callers can paginate seamlessly forward.
    pub fn read_lines_from_offset(
        &self,
        start_offset: u64,
        max_lines: usize,
        max_bytes: usize,
    ) -> io::Result<LargeFileWindow> {
        if start_offset >= self.size_bytes || max_lines == 0 || max_bytes == 0 {
            return Ok(LargeFileWindow {
                start_offset: start_offset.min(self.size_bytes),
                end_offset: start_offset.min(self.size_bytes),
                total_bytes: self.size_bytes,
                start_line: None,
                content: String::new(),
                lines: Vec::new(),
                is_eof: start_offset >= self.size_bytes,
            });
        }

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(start_offset))?;

        let mut collected = Vec::new();
        let mut lines_seen = 0usize;
        let mut chunk = vec![0u8; STREAM_CHUNK_BYTES.min(max_bytes)];

        while collected.len() < max_bytes && lines_seen < max_lines {
            let remaining = max_bytes - collected.len();
            let to_read = chunk.len().min(remaining);
            let n = file.read(&mut chunk[..to_read])?;
            if n == 0 {
                break;
            }
            let mut take_end = n;
            for (idx, &b) in chunk[..n].iter().enumerate() {
                if b == b'\n' {
                    lines_seen += 1;
                    if lines_seen == max_lines {
                        take_end = idx + 1;
                        break;
                    }
                }
            }
            collected.extend_from_slice(&chunk[..take_end]);
            if lines_seen >= max_lines {
                break;
            }
        }

        let end_offset = start_offset + collected.len() as u64;
        let content = String::from_utf8_lossy(&collected).into_owned();
        let lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();

        Ok(LargeFileWindow {
            start_offset,
            end_offset,
            total_bytes: self.size_bytes,
            start_line: None,
            content,
            lines,
            is_eof: end_offset >= self.size_bytes,
        })
    }

    /// Streams in constant-size chunks (O(1) memory) to locate 0-based `start_line`
    /// and returns up to `max_lines` lines starting there.
    pub fn read_line_window(
        &self,
        start_line: usize,
        max_lines: usize,
    ) -> io::Result<LargeFileWindow> {
        let mut file = File::open(&self.path)?;
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        let mut cur_line = 0usize;
        let mut offset = 0u64;
        let mut target_offset: Option<u64> = if start_line == 0 { Some(0) } else { None };

        while target_offset.is_none() {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for (idx, &b) in buf[..n].iter().enumerate() {
                if b == b'\n' {
                    cur_line += 1;
                    if cur_line == start_line {
                        target_offset = Some(offset + idx as u64 + 1);
                        break;
                    }
                }
            }
            offset += n as u64;
        }

        let Some(start_offset) = target_offset else {
            return Ok(LargeFileWindow {
                start_offset: self.size_bytes,
                end_offset: self.size_bytes,
                total_bytes: self.size_bytes,
                start_line: Some(start_line),
                content: String::new(),
                lines: Vec::new(),
                is_eof: true,
            });
        };

        // Cap a single line-window read to 4 MiB to guarantee bounded memory even on huge single-line files.
        let mut window = self.read_lines_from_offset(start_offset, max_lines, 4 * 1024 * 1024)?;
        window.start_line = Some(start_line);
        Ok(window)
    }

    /// Reads up to `max_bytes` starting at `offset` and formats them as a 16-byte-per-row hex view.
    pub fn read_hex_window(&self, offset: u64, max_bytes: usize) -> io::Result<String> {
        let bytes = self.read_byte_window(offset, max_bytes)?;
        Ok(format_hex_view(&bytes, offset))
    }
}

/// Formats `bytes` into a 16-byte-per-row hexadecimal + ASCII dump starting at `base_offset`.
///
/// Example row:
/// `00000000  48 65 6c 6c 6f 2c 20 57  6f 72 6c 64 21 0a 00 ff  |Hello, World!...|`
pub fn format_hex_view(bytes: &[u8], base_offset: u64) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let max_addr = base_offset.saturating_add(bytes.len() as u64);
    let addr_width = if max_addr > u32::MAX as u64 { 12 } else { 8 };

    let mut lines = Vec::with_capacity(bytes.len().div_ceil(16));
    for (row_idx, chunk) in bytes.chunks(16).enumerate() {
        let addr = base_offset + (row_idx as u64) * 16;
        let mut line = String::with_capacity(addr_width + 72);
        line.push_str(&format!("{addr:0>width$x}  ", width = addr_width));

        for col in 0..16 {
            if col == 8 {
                line.push(' ');
            }
            if let Some(&b) = chunk.get(col) {
                line.push_str(&format!("{b:02x}"));
            } else {
                line.push_str("  ");
            }
            if col < 15 {
                line.push(' ');
            }
        }

        line.push_str("  |");
        for &b in chunk {
            if (0x20..=0x7e).contains(&b) {
                line.push(b as char);
            } else {
                line.push('.');
            }
        }
        line.push('|');
        lines.push(line);
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("glcode-large-{name}-{nanos}.log"))
    }

    #[test]
    fn large_file_viewer_reads_windows_without_loading_whole_file() {
        let path = temp_file("window");
        {
            let mut f = File::create(&path).unwrap();
            for i in 0..5_000 {
                writeln!(
                    f,
                    "2026-12-01T12:00:00Z INFO event_id={i:05} payload=abcdef"
                )
                .unwrap();
            }
        }

        let viewer = LargeFileViewer::open(&path).unwrap();
        assert!(viewer.is_read_only());
        assert!(viewer.len_bytes() > 200_000);

        // Read middle lines directly via streaming line window.
        let win = viewer.read_line_window(2_500, 5).unwrap();
        assert_eq!(win.start_line, Some(2_500));
        assert_eq!(win.lines.len(), 5);
        assert!(win.lines[0].contains("event_id=02500"));
        assert!(win.lines[4].contains("event_id=02504"));
        assert!(!win.is_eof);

        // Paginate forward by byte offset.
        let next = viewer
            .read_lines_from_offset(win.end_offset, 3, 64 * 1024)
            .unwrap();
        assert_eq!(next.lines.len(), 3);
        assert!(next.lines[0].contains("event_id=02505"));

        // Sparse seek at a huge offset in a sparse file (simulating > 100 MB file in O(1) disk/RAM).
        let sparse_path = temp_file("sparse100mb");
        {
            let mut f = File::create(&sparse_path).unwrap();
            f.seek(SeekFrom::Start(100 * 1024 * 1024)).unwrap();
            f.write_all(b"TAIL_MARKER_100MB\n").unwrap();
        }
        let sparse = LargeFileViewer::open(&sparse_path).unwrap();
        assert!(sparse.len_bytes() > 100 * 1024 * 1024);
        let tail = sparse.read_text_window(100 * 1024 * 1024, 64).unwrap();
        assert_eq!(tail.content, "TAIL_MARKER_100MB\n");
        assert!(tail.is_eof);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&sparse_path);
    }

    #[test]
    fn format_hex_view_renders_16_bytes_per_row_with_aligned_ascii() {
        let sample = b"Hello, World!\n\x00\xffXYZ";
        let dump = format_hex_view(sample, 0x100);
        let rows: Vec<&str> = dump.lines().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            "00000100  48 65 6c 6c 6f 2c 20 57  6f 72 6c 64 21 0a 00 ff  |Hello, World!...|"
        );
        assert_eq!(
            rows[1],
            "00000110  58 59 5a                                          |XYZ|"
        );
        // Verify ASCII column '|' aligns vertically across full and partial rows!
        assert_eq!(rows[0].find('|'), rows[1].find('|'));
    }
}
