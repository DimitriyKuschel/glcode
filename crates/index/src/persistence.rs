//! Compact binary snapshot persistence (`.glcode/index.bin`) for incremental cold restarts.
//!
//! Stores file manifests with content hashes, extracted stub symbols, Go subtest
//! discoveries, trigrams, and Go project metadata under a versioned `GLCX` header.
//! Writes atomically via temp file + rename to avoid cache corruption on crash.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::frameworks::FileFrameworkInfo;
use crate::hash::ContentHash;
use crate::metadata::{GoModuleInfo, GoWorkspaceInfo};
use crate::symbols::{GoSubtestDiscovery, Language, SymbolKind, SymbolRecord};
use crate::trigram::FileId;
use crate::{IndexedFileEntry, WorkspaceIndex};

const MAGIC: &[u8; 4] = b"GLCX";
/// Version 3 adds the analyzer fingerprint after the version; version 2 caches (same layout
/// without it) still load, as stale analysis.
const FORMAT_VERSION: u16 = 3;
const FORMAT_VERSION_NO_FINGERPRINT: u16 = 2;

/// Hash of the extractor sources (see `build.rs`). A cache written by a different analyzer is
/// still loaded, so the IDE opens instantly with it, but every file is marked for re-parsing:
/// the next refresh re-extracts all files instead of trusting their cached symbols.
const ANALYZER_FINGERPRINT: &str = env!("GLCODE_INDEX_ANALYZER_FINGERPRINT");

/// Serializes `index` into a compact binary byte buffer ready for disk persistence.
pub fn serialize_index(index: &WorkspaceIndex) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64 * 1024);
    buf.extend_from_slice(MAGIC);
    write_u16(&mut buf, FORMAT_VERSION);
    write_str(&mut buf, ANALYZER_FINGERPRINT);

    // 1. Files (with mtime for stat-fast warm reloads)
    let files = index.files();
    write_u32(&mut buf, files.len() as u32);
    for f in files {
        write_u32(&mut buf, f.id);
        write_str(&mut buf, &f.rel_path);
        write_u64(&mut buf, f.size_bytes);
        write_i64(&mut buf, f.mtime_secs);
        write_u32(&mut buf, f.mtime_nanos);
        write_u64(&mut buf, f.content_hash.0);
        write_u8(&mut buf, f.language.to_u8());
        write_opt_str(&mut buf, f.package_name.as_deref());
        write_opt_u32(&mut buf, f.has_go_main);
    }

    // 2. Symbols
    let symbols = index.symbols();
    write_u32(&mut buf, symbols.len() as u32);
    for s in symbols {
        write_u32(&mut buf, s.file_id);
        write_str(&mut buf, &s.name);
        write_str(&mut buf, &s.qualified_name);
        write_u8(&mut buf, s.kind.to_u8());
        write_opt_str(&mut buf, s.container.as_deref());
        write_opt_str(&mut buf, s.package.as_deref());
        write_u8(&mut buf, u8::from(s.exported));
        write_u32(&mut buf, s.line);
        write_u32(&mut buf, s.column);
    }

    // 3. Go subtests per file
    let subtests = index.all_go_subtests();
    write_u32(&mut buf, subtests.len() as u32);
    for (file_id, sub) in subtests {
        write_u32(&mut buf, file_id);
        write_str(&mut buf, &sub.parent_test);
        write_str(&mut buf, &sub.subtest_name);
        write_u32(&mut buf, sub.line);
        write_u32(&mut buf, sub.column);
        write_u8(&mut buf, u8::from(sub.is_table_driven));
    }

    // 4. Trigrams per file
    let mut file_tris: Vec<(FileId, &[u32])> = index.trigrams.file_trigrams_iter().collect();
    file_tris.sort_by_key(|(fid, _)| *fid);
    write_u32(&mut buf, file_tris.len() as u32);
    for (fid, tris) in file_tris {
        write_u32(&mut buf, fid);
        write_u32(&mut buf, tris.len() as u32);
        for &t in tris {
            write_u32(&mut buf, t);
        }
    }

    // 5. Go modules & workspace
    write_u32(&mut buf, index.metadata.go_modules.len() as u32);
    for gm in &index.metadata.go_modules {
        write_str(&mut buf, &gm.rel_dir);
        write_str(&mut buf, &gm.module_path);
        write_opt_str(&mut buf, gm.go_version.as_deref());
    }

    match &index.metadata.go_workspace {
        Some(gw) => {
            write_u8(&mut buf, 1);
            write_opt_str(&mut buf, gw.go_version.as_deref());
            write_u32(&mut buf, gw.use_dirs.len() as u32);
            for d in &gw.use_dirs {
                write_str(&mut buf, d);
            }
        }
        None => write_u8(&mut buf, 0),
    }

    // 6. Framework discoveries per file (endpoints, inspections, Swoole/CI4/CI3 refs)
    let mut fw_entries: Vec<(FileId, &FileFrameworkInfo)> = index.file_frameworks_iter().collect();
    fw_entries.sort_by_key(|(fid, _)| *fid);
    write_u32(&mut buf, fw_entries.len() as u32);
    for (fid, info) in fw_entries {
        write_u32(&mut buf, fid);
        let json = serde_json::to_vec(info).unwrap_or_default();
        write_u32(&mut buf, json.len() as u32);
        buf.extend_from_slice(&json);
    }

    buf
}

/// Atomically writes serialized index bytes to `cache_path` via temp file + fsync + rename.
///
/// The temp file is private to this process (`index.bin.<pid>.<n>.tmp`): two IDE windows on the
/// same project used to write one shared `index.bin.tmp` concurrently and could rename an
/// interleaved, corrupt file into place. Temp files left by processes that died mid-write
/// (a CLI run exiting while its background save is still writing) are removed.
pub fn write_cache_bytes_atomic(buf: &[u8], cache_path: &Path) -> io::Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static SEQ: AtomicU32 = AtomicU32::new(0);

    let parent = cache_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = cache_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "index.bin".into());
    remove_stale_temp_files(parent, &file_name);
    let tmp_path = parent.join(format!(
        "{file_name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let res = (|| {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(buf)?;
        f.sync_all()?;
        fs::rename(&tmp_path, cache_path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

/// Removes `<file_name>.tmp` (the old shared name) and `<file_name>.<pid>.<n>.tmp` files whose
/// writer process no longer exists.
fn remove_stale_temp_files(dir: &Path, file_name: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{file_name}.");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = name.strip_prefix(&prefix) else {
            continue;
        };
        let stale = if rest == "tmp" {
            true
        } else {
            match rest
                .strip_suffix(".tmp")
                .and_then(|m| m.split('.').next())
                .and_then(|p| p.parse::<u32>().ok())
            {
                Some(pid) => pid != std::process::id() && !process_alive(pid),
                None => false,
            }
        };
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/proc").join(pid.to_string()).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Without a cheap liveness check, keep the file: it is only clutter.
        let _ = pid;
        true
    }
}

/// Serializes `index` atomically to `cache_path`.
pub fn save_index(index: &WorkspaceIndex, cache_path: &Path) -> io::Result<()> {
    let buf = serialize_index(index);
    write_cache_bytes_atomic(&buf, cache_path)
}

/// Loads a previously persisted `WorkspaceIndex` from `cache_path`.
pub fn load_index(root: &Path, cache_path: &Path) -> io::Result<WorkspaceIndex> {
    let mut raw = Vec::new();
    fs::File::open(cache_path)?.read_to_end(&mut raw)?;
    let mut cur = Reader::new(&raw);

    let magic = cur.read_exact(4)?;
    if magic != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid GLCode index cache magic",
        ));
    }
    let version = cur.read_u16()?;
    let stale_analysis = match version {
        FORMAT_VERSION => cur.read_str()? != ANALYZER_FINGERPRINT,
        FORMAT_VERSION_NO_FINGERPRINT => true,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported GLCode index cache version {version}"),
            ))
        }
    };

    let mut idx = WorkspaceIndex::empty(root.to_path_buf());

    // 1. Files
    let file_count = cur.read_u32()? as usize;
    for _ in 0..file_count {
        let id = cur.read_u32()?;
        let rel_path = cur.read_str()?;
        let size_bytes = cur.read_u64()?;
        let mtime_secs = cur.read_i64()?;
        let mtime_nanos = cur.read_u32()?;
        let content_hash = ContentHash(cur.read_u64()?);
        let language = Language::from_u8(cur.read_u8()?);
        let package_name = cur.read_opt_str()?;
        let has_go_main = cur.read_opt_u32()?;
        idx.insert_restored_file(IndexedFileEntry {
            id,
            rel_path,
            size_bytes,
            mtime_secs,
            mtime_nanos,
            content_hash,
            language,
            package_name,
            has_go_main,
        });
    }

    // 2. Symbols
    let sym_count = cur.read_u32()? as usize;
    for _ in 0..sym_count {
        let file_id = cur.read_u32()?;
        let name = cur.read_str()?;
        let qualified_name = cur.read_str()?;
        let kind = SymbolKind::from_u8(cur.read_u8()?);
        let container = cur.read_opt_str()?;
        let package = cur.read_opt_str()?;
        let exported = cur.read_u8()? != 0;
        let line = cur.read_u32()?;
        let column = cur.read_u32()?;
        idx.insert_restored_symbol(SymbolRecord {
            file_id,
            name,
            qualified_name,
            kind,
            container,
            package,
            exported,
            line,
            column,
        });
    }

    // 3. Go subtests
    let sub_count = cur.read_u32()? as usize;
    for _ in 0..sub_count {
        let file_id = cur.read_u32()?;
        let parent_test = cur.read_str()?;
        let subtest_name = cur.read_str()?;
        let line = cur.read_u32()?;
        let column = cur.read_u32()?;
        let is_table_driven = cur.read_u8()? != 0;
        idx.insert_restored_subtest(
            file_id,
            GoSubtestDiscovery {
                parent_test,
                subtest_name,
                line,
                column,
                is_table_driven,
            },
        );
    }

    // 4. Trigrams
    let tri_file_count = cur.read_u32()? as usize;
    for _ in 0..tri_file_count {
        let fid = cur.read_u32()?;
        let tlen = cur.read_u32()? as usize;
        let mut tris = Vec::with_capacity(tlen);
        for _ in 0..tlen {
            tris.push(cur.read_u32()?);
        }
        idx.trigrams.restore_file_trigrams(fid, tris);
    }

    // 5. Go modules & workspace
    let mod_count = cur.read_u32()? as usize;
    for _ in 0..mod_count {
        let rel_dir = cur.read_str()?;
        let module_path = cur.read_str()?;
        let go_version = cur.read_opt_str()?;
        idx.metadata.go_modules.push(GoModuleInfo {
            rel_dir,
            module_path,
            go_version,
        });
    }

    let has_ws = cur.read_u8()?;
    if has_ws != 0 {
        let go_version = cur.read_opt_str()?;
        let dir_count = cur.read_u32()? as usize;
        let mut use_dirs = Vec::with_capacity(dir_count);
        for _ in 0..dir_count {
            use_dirs.push(cur.read_str()?);
        }
        idx.metadata.go_workspace = Some(GoWorkspaceInfo {
            go_version,
            use_dirs,
        });
    }

    // 6. Framework discoveries
    let fw_count = cur.read_u32()? as usize;
    for _ in 0..fw_count {
        let fid = cur.read_u32()?;
        let blen = cur.read_u32()? as usize;
        let bytes = cur.read_exact(blen)?;
        if let Ok(info) = serde_json::from_slice::<FileFrameworkInfo>(bytes) {
            idx.insert_restored_framework(fid, info);
        }
    }

    idx.rebuild_framework_metadata();
    idx.rebuild_run_markers();
    if stale_analysis {
        idx.invalidate_analysis();
    }
    Ok(idx)
}

fn write_u8(buf: &mut Vec<u8>, v: u8) {
    buf.push(v);
}
fn write_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn write_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn write_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn write_i64(buf: &mut Vec<u8>, v: i64) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn write_str(buf: &mut Vec<u8>, s: &str) {
    write_u32(buf, s.len() as u32);
    buf.extend_from_slice(s.as_bytes());
}
fn write_opt_str(buf: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(val) => {
            write_u8(buf, 1);
            write_str(buf, val);
        }
        None => write_u8(buf, 0),
    }
}
fn write_opt_u32(buf: &mut Vec<u8>, v: Option<u32>) {
    match v {
        Some(val) => {
            write_u8(buf, 1);
            write_u32(buf, val);
        }
        None => write_u8(buf, 0),
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_exact(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.pos + n > self.data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated GLCode index cache",
            ));
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        let b = self.read_exact(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> io::Result<u64> {
        let b = self.read_exact(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64(&mut self) -> io::Result<i64> {
        let b = self.read_exact(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_str(&mut self) -> io::Result<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_exact(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn read_opt_str(&mut self) -> io::Result<Option<String>> {
        if self.read_u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some(self.read_str()?))
        }
    }

    fn read_opt_u32(&mut self) -> io::Result<Option<u32>> {
        if self.read_u8()? == 0 {
            Ok(None)
        } else {
            Ok(Some(self.read_u32()?))
        }
    }
}
