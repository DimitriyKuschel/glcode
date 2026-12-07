//! Local file-based plugin installer, persistent directory loader, and uninstaller.
//!
//! Supports installing plugins offline from local files selected by the user:
//! - `plugin.toml` / `*.toml` (standalone manifest or manifest inside a plugin directory)
//! - `*.wasm` (sandbox-validated WebAssembly module, standalone or paired with adjacent `plugin.toml`)
//! - `*.glcode-plugin` / `*.zip` (ZIP archive containing `plugin.toml` and assets)
//! - `*.tar.gz` / `*.tgz` (gzipped TAR archive containing `plugin.toml` and assets)
//!
//! All archive extractors strictly reject path traversal (`..`, absolute paths, symlinks)
//! and bound total extracted size to protect the user environment.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use flate2::read::{DeflateDecoder, GzDecoder};
use glcode_plugin_api::{
    current_api_version, DeclarativeContributions, PluginManifest, PluginTier,
};
use semver::Version;

use crate::host::{HostError, PluginHost};
use crate::wasm_sandbox::{validate_wasm_plugin, WasmSandboxConfig};

/// Maximum cumulative bytes accepted when unpacking a single plugin archive (64 MiB).
const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of entries allowed inside a plugin archive.
const MAX_ARCHIVE_ENTRIES: usize = 2048;

/// Sanitizes a plugin ID into a single safe directory name under `plugins_dir`.
pub fn plugin_dir_name(plugin_id: &str) -> String {
    let clean: String = plugin_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('.');
    if trimmed.is_empty() {
        "plugin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Validates and installs a plugin from a local file (`plugin.toml`, `.glcode-plugin`,
/// `.zip`, `.tar.gz`, `.tgz`, or `.wasm`) into `plugins_dir` and registers it in `host`.
///
/// Returns the installed plugin's ID on success.
pub fn install_plugin_from_file(
    host: &mut PluginHost,
    plugins_dir: &Path,
    source_file: &Path,
    replace_existing: bool,
) -> Result<String, HostError> {
    if !source_file.is_file() {
        return Err(HostError::InstallError(format!(
            "selected plugin file does not exist: {}",
            source_file.display()
        )));
    }
    fs::create_dir_all(plugins_dir).map_err(|e| HostError::Io(e.to_string()))?;

    let staging = make_staging_dir(plugins_dir)?;
    let install_res = (|| -> Result<String, HostError> {
        let lower_name = source_file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let staged_root = if lower_name.ends_with(".glcode-plugin") || lower_name.ends_with(".zip")
        {
            let bytes = fs::read(source_file).map_err(|e| HostError::Io(e.to_string()))?;
            extract_zip_safe(&bytes, &staging)?;
            locate_manifest_dir(&staging)?
        } else if lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz") {
            let bytes = fs::read(source_file).map_err(|e| HostError::Io(e.to_string()))?;
            extract_tar_gz_safe(&bytes, &staging)?;
            locate_manifest_dir(&staging)?
        } else if lower_name.ends_with(".toml") {
            stage_from_toml(source_file, &staging)?
        } else if lower_name.ends_with(".wasm") {
            stage_from_wasm(source_file, &staging)?
        } else {
            return Err(HostError::InstallError(format!(
                "unsupported plugin file format '{}'. Supported formats: .glcode-plugin, .zip, .tar.gz, .tgz, plugin.toml, .wasm",
                source_file.display()
            )));
        };

        let manifest_path = staged_root.join("plugin.toml");
        let raw_manifest = fs::read_to_string(&manifest_path)
            .map_err(|e| HostError::InstallError(format!("failed to read plugin.toml: {e}")))?;
        let manifest = PluginManifest::from_toml_str(&raw_manifest)?;
        manifest.validate()?;

        let plugin_id = manifest.id.clone();

        // Protect built-in plugins from being overwritten by local files.
        if let Some(existing) = host.get(&plugin_id) {
            if existing.builtin {
                return Err(HostError::InstallError(format!(
                    "cannot overwrite built-in plugin '{plugin_id}'"
                )));
            }
            if !replace_existing {
                return Err(HostError::AlreadyRegistered(plugin_id));
            }
        }

        // Validate the staged directory in a temporary shadow host before committing to disk
        // so invalid manifests, missing assets, or forbidden WASM imports leave existing state untouched!
        let mut validator_host = PluginHost::new(host.host_api_version().clone());
        load_plugin_from_dir(&mut validator_host, &staged_root)?;

        // Commit staged plugin into `<plugins_dir>/<safe_id>/`.
        let final_dir = plugins_dir.join(plugin_dir_name(&plugin_id));
        if final_dir.exists() {
            fs::remove_dir_all(&final_dir).map_err(|e| HostError::Io(e.to_string()))?;
        }
        copy_dir_recursive(&staged_root, &final_dir).map_err(|e| HostError::Io(e.to_string()))?;

        // Replace existing user plugin in live host if updating.
        if host.get(&plugin_id).is_some() {
            let _ = host.unregister(&plugin_id);
        }
        load_plugin_from_dir(host, &final_dir)?;
        Ok(plugin_id)
    })();

    let _ = fs::remove_dir_all(&staging);
    install_res
}

/// Loads all valid user-installed plugins stored under `plugins_dir` into `host`.
/// Broken plugin subdirectories are reported as warning strings without aborting startup.
pub fn load_installed_plugins(host: &mut PluginHost, plugins_dir: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    let Ok(entries) = fs::read_dir(plugins_dir) else {
        return warnings;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            !p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with('.'))
        })
        .collect();
    subdirs.sort();

    for dir in subdirs {
        if !dir.join("plugin.toml").is_file() {
            continue;
        }
        if let Err(err) = load_plugin_from_dir(host, &dir) {
            warnings.push(format!("Skipped plugin in '{}': {err}", dir.display()));
        }
    }
    warnings
}

/// Loads a single plugin directory (Tier 1 Declarative, Tier 2 WASM, or Tier 3 ExternalProcess)
/// into `host`, attaching its `root_dir`.
pub fn load_plugin_from_dir(host: &mut PluginHost, dir: &Path) -> Result<String, HostError> {
    let manifest_path = dir.join("plugin.toml");
    let raw = fs::read_to_string(&manifest_path).map_err(|e| {
        HostError::InstallError(format!(
            "missing or unreadable plugin.toml in '{}': {e}",
            dir.display()
        ))
    })?;
    let manifest = PluginManifest::from_toml_str(&raw)?;
    manifest.validate()?;
    let id = manifest.id.clone();

    match manifest.tier {
        PluginTier::Declarative => host.load_declarative_dir(dir),
        PluginTier::Wasm => {
            let entry = manifest.entry.as_deref().ok_or_else(|| {
                HostError::InstallError(format!("WASM plugin '{id}' is missing 'entry' field"))
            })?;
            let rel = sanitize_relative_path(entry)?;
            let wasm_path = dir.join(&rel);
            let wasm_bytes = fs::read(&wasm_path).map_err(|e| {
                HostError::InstallError(format!(
                    "failed to read WASM binary '{}' for plugin '{id}': {e}",
                    wasm_path.display()
                ))
            })?;
            host.register_wasm_plugin_at(
                manifest,
                &wasm_bytes,
                &WasmSandboxConfig::default(),
                Some(dir.to_path_buf()),
            )?;
            Ok(id)
        }
        PluginTier::ExternalProcess => {
            host.register_external_plugin_at(manifest, Some(dir.to_path_buf()))?;
            Ok(id)
        }
    }
}

/// Uninstalls a user-installed plugin from `host` and deletes its installed directory from `plugins_dir`.
/// Refuses to uninstall built-in bundled plugins.
pub fn uninstall_plugin_from_dir(
    host: &mut PluginHost,
    plugins_dir: &Path,
    plugin_id: &str,
) -> Result<(), HostError> {
    let Some(reg) = host.get(plugin_id) else {
        return Err(HostError::NotFound(plugin_id.to_string()));
    };
    if reg.builtin {
        return Err(HostError::CannotUninstallBuiltin(plugin_id.to_string()));
    }
    let root_dir = reg.root_dir.clone();
    host.unregister(plugin_id)?;

    // Delete either the recorded root_dir (if inside plugins_dir) or `<plugins_dir>/<safe_id>`.
    let canonical_store = fs::canonicalize(plugins_dir).ok();
    if let Some(dir) = root_dir {
        let safe_to_remove = match (&canonical_store, fs::canonicalize(&dir).ok()) {
            (Some(store), Some(target)) => target.starts_with(store) && target != *store,
            _ => false,
        };
        if safe_to_remove {
            let _ = fs::remove_dir_all(&dir);
        }
    }
    let fallback_dir = plugins_dir.join(plugin_dir_name(plugin_id));
    if fallback_dir.is_dir() {
        let _ = fs::remove_dir_all(&fallback_dir);
    }
    Ok(())
}

// ----------------------------------------------------------------------------------------
// Staging helpers for .toml, .wasm, .zip/.glcode-plugin, .tar.gz/.tgz
// ----------------------------------------------------------------------------------------

fn make_staging_dir(plugins_dir: &Path) -> Result<PathBuf, HostError> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging = plugins_dir.join(format!(".staging-{pid}-{nanos}"));
    fs::create_dir_all(&staging).map_err(|e| HostError::Io(e.to_string()))?;
    Ok(staging)
}

fn stage_from_toml(source_toml: &Path, staging: &Path) -> Result<PathBuf, HostError> {
    let raw = fs::read_to_string(source_toml).map_err(|e| HostError::Io(e.to_string()))?;
    let manifest = PluginManifest::from_toml_str(&raw)?;
    manifest.validate()?;

    let out_dir = staging.join("plugin");
    fs::create_dir_all(&out_dir).map_err(|e| HostError::Io(e.to_string()))?;
    fs::write(out_dir.join("plugin.toml"), &raw).map_err(|e| HostError::Io(e.to_string()))?;

    // Copy any referenced relative assets (themes, snippets, keymaps, schemas, wasm entry) from parent dir.
    if let Some(parent) = source_toml.parent() {
        let mut rel_files: Vec<String> = Vec::new();
        for t in &manifest.contributions.themes {
            rel_files.push(t.path.clone());
        }
        for s in &manifest.contributions.snippets {
            rel_files.push(s.path.clone());
        }
        for k in &manifest.contributions.keymaps {
            rel_files.push(k.path.clone());
        }
        for j in &manifest.contributions.json_schemas {
            rel_files.push(j.schema_path.clone());
        }
        for g in &manifest.contributions.grammars {
            if let Some(ref wp) = g.wasm_path {
                rel_files.push(wp.clone());
            }
        }
        for pt in &manifest.contributions.project_templates {
            if let Some(ref p) = pt.path {
                rel_files.push(p.clone());
            }
        }
        if manifest.tier == PluginTier::Wasm {
            if let Some(ref entry) = manifest.entry {
                rel_files.push(entry.clone());
            }
        }

        for rel in rel_files {
            let safe_rel = sanitize_relative_path(&rel)?;
            let src = parent.join(&safe_rel);
            let dst = out_dir.join(&safe_rel);
            if src.is_file() {
                if let Some(p) = dst.parent() {
                    fs::create_dir_all(p).map_err(|e| HostError::Io(e.to_string()))?;
                }
                fs::copy(&src, &dst).map_err(|e| HostError::Io(e.to_string()))?;
            } else if src.is_dir() {
                copy_dir_recursive(&src, &dst).map_err(|e| HostError::Io(e.to_string()))?;
            }
        }
    }

    Ok(out_dir)
}

fn stage_from_wasm(source_wasm: &Path, staging: &Path) -> Result<PathBuf, HostError> {
    let wasm_bytes = fs::read(source_wasm).map_err(|e| HostError::Io(e.to_string()))?;
    let file_name = source_wasm
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin.wasm")
        .to_string();

    // If an adjacent `plugin.toml` references this WASM file, install using that manifest!
    if let Some(parent) = source_wasm.parent() {
        let sibling_manifest = parent.join("plugin.toml");
        if sibling_manifest.is_file() {
            if let Ok(raw) = fs::read_to_string(&sibling_manifest) {
                if let Ok(m) = PluginManifest::from_toml_str(&raw) {
                    if m.tier == PluginTier::Wasm
                        && m.entry.as_deref().is_some_and(|e| {
                            Path::new(e).file_name().and_then(|s| s.to_str()) == Some(&file_name)
                        })
                    {
                        return stage_from_toml(&sibling_manifest, staging);
                    }
                }
            }
        }
    }

    // Standalone `.wasm` file: validate against sandbox with empty permissions first.
    let validated = validate_wasm_plugin(
        &wasm_bytes,
        &glcode_plugin_api::PermissionSet::default(),
        &WasmSandboxConfig::default(),
    )?;

    let stem = source_wasm
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin");
    let slug: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "module" } else { slug };

    let export_names: Vec<String> = validated
        .exports
        .iter()
        .take(6)
        .map(|e| e.name.clone())
        .collect();
    let description = if export_names.is_empty() {
        format!("Locally installed WebAssembly plugin ({file_name}).")
    } else {
        format!(
            "Locally installed WebAssembly plugin ({file_name}). Exports: {}.",
            export_names.join(", ")
        )
    };

    let manifest = PluginManifest {
        id: format!("local.wasm.{slug}"),
        name: stem.replace(['-', '_'], " "),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Wasm,
        description,
        author: "Local Install".to_string(),
        license: "Unknown".to_string(),
        entry: Some(file_name.clone()),
        capabilities: Vec::new(),
        contributions: DeclarativeContributions::default(),
    };
    let toml_str = manifest.to_toml_string()?;

    let out_dir = staging.join("plugin");
    fs::create_dir_all(&out_dir).map_err(|e| HostError::Io(e.to_string()))?;
    fs::write(out_dir.join("plugin.toml"), toml_str).map_err(|e| HostError::Io(e.to_string()))?;
    fs::write(out_dir.join(&file_name), &wasm_bytes).map_err(|e| HostError::Io(e.to_string()))?;
    Ok(out_dir)
}

fn locate_manifest_dir(staging: &Path) -> Result<PathBuf, HostError> {
    if staging.join("plugin.toml").is_file() {
        return Ok(staging.to_path_buf());
    }
    // Check single top-level directory inside archive (common packaging convention).
    let mut subdirs: Vec<PathBuf> = fs::read_dir(staging)
        .map_err(|e| HostError::Io(e.to_string()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for dir in subdirs {
        if dir.join("plugin.toml").is_file() {
            return Ok(dir);
        }
    }
    Err(HostError::InstallError(
        "archive does not contain a 'plugin.toml' manifest at root or top-level folder".into(),
    ))
}

fn sanitize_relative_path(raw: &str) -> Result<PathBuf, HostError> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(HostError::InstallError(format!(
            "invalid empty archive path '{raw}'"
        )));
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(&trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => clean.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(HostError::InstallError(format!(
                    "unsafe path traversal rejected: '{raw}'"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(HostError::InstallError(format!("invalid path '{raw}'")));
    }
    Ok(clean)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if ft.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------------------------
// Clean-room safe ZIP (.zip / .glcode-plugin) extractor (STORE=0 + DEFLATE=8 via flate2)
// ----------------------------------------------------------------------------------------

fn read_u16_le(data: &[u8], off: usize) -> Result<u16, HostError> {
    let b = data
        .get(off..off + 2)
        .ok_or_else(|| HostError::InstallError("truncated ZIP archive".into()))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Result<u32, HostError> {
    let b = data
        .get(off..off + 4)
        .ok_or_else(|| HostError::InstallError("truncated ZIP archive".into()))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn extract_zip_safe(data: &[u8], dest: &Path) -> Result<(), HostError> {
    // Locate End of Central Directory (EOCD) signature 0x06054b50 from the tail.
    if data.len() < 22 {
        return Err(HostError::InstallError(
            "invalid ZIP archive: too small".into(),
        ));
    }
    let search_start = data.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (search_start..=data.len() - 22).rev() {
        if &data[i..i + 4] == b"PK\x05\x06" {
            let comment_len = read_u16_le(data, i + 20)? as usize;
            if i + 22 + comment_len == data.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| {
        HostError::InstallError("invalid ZIP archive: missing central directory".into())
    })?;

    let entry_count = read_u16_le(data, eocd + 10)? as usize;
    let cd_size = read_u32_le(data, eocd + 12)? as usize;
    let cd_offset = read_u32_le(data, eocd + 16)? as usize;
    if entry_count > MAX_ARCHIVE_ENTRIES {
        return Err(HostError::InstallError(format!(
            "ZIP archive has too many entries ({entry_count} > {MAX_ARCHIVE_ENTRIES})"
        )));
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| HostError::InstallError("corrupt ZIP central directory offset".into()))?;

    let mut pos = cd_offset;
    let mut total_unpacked = 0u64;
    let mut seen_local_headers = std::collections::HashSet::new();

    for _ in 0..entry_count {
        if pos + 46 > cd_end || &data[pos..pos + 4] != b"PK\x01\x02" {
            return Err(HostError::InstallError(
                "corrupt ZIP central directory entry".into(),
            ));
        }
        let method = read_u16_le(data, pos + 10)?;
        let expected_crc = read_u32_le(data, pos + 16)?;
        let comp_size = read_u32_le(data, pos + 20)? as usize;
        let uncomp_size = read_u32_le(data, pos + 24)? as u64;
        let name_len = read_u16_le(data, pos + 28)? as usize;
        let extra_len = read_u16_le(data, pos + 30)? as usize;
        let comment_len = read_u16_le(data, pos + 32)? as usize;
        let ext_attrs = read_u32_le(data, pos + 38)?;
        let local_off = read_u32_le(data, pos + 42)? as usize;

        let name_end = pos + 46 + name_len;
        if name_end > cd_end {
            return Err(HostError::InstallError("truncated ZIP entry name".into()));
        }
        let raw_name = std::str::from_utf8(&data[pos + 46..name_end])
            .map_err(|_| HostError::InstallError("non-UTF8 filename in ZIP archive".into()))?;
        pos = name_end + extra_len + comment_len;

        // Skip Unix symlinks (mode 0o120000 in upper 16 bits of external attributes).
        let unix_mode = (ext_attrs >> 16) & 0o170000;
        if unix_mode == 0o120000 {
            return Err(HostError::InstallError(format!(
                "symlinks are not permitted in plugin archives: '{raw_name}'"
            )));
        }

        if raw_name.ends_with('/') {
            let rel = sanitize_relative_path(raw_name.trim_end_matches('/'))?;
            fs::create_dir_all(dest.join(rel)).map_err(|e| HostError::Io(e.to_string()))?;
            continue;
        }

        let rel = sanitize_relative_path(raw_name)?;
        // Several central-directory entries pointing at one local header is a classic
        // zip-bomb trick (one small payload, extracted thousands of times).
        if !seen_local_headers.insert(local_off) {
            return Err(HostError::InstallError(format!(
                "ZIP entry '{raw_name}' reuses another entry's data (overlapping entries)"
            )));
        }

        // Read local file header to find payload start.
        if local_off + 30 > data.len() || &data[local_off..local_off + 4] != b"PK\x03\x04" {
            return Err(HostError::InstallError(
                "corrupt ZIP local file header".into(),
            ));
        }
        let lh_name_len = read_u16_le(data, local_off + 26)? as usize;
        let lh_extra_len = read_u16_le(data, local_off + 28)? as usize;
        let payload_start = local_off + 30 + lh_name_len + lh_extra_len;
        let payload_end = payload_start
            .checked_add(comp_size)
            .filter(|&e| e <= data.len())
            .ok_or_else(|| HostError::InstallError("corrupt ZIP entry payload bounds".into()))?;
        let payload = &data[payload_start..payload_end];

        // The budget left for this entry is what remains of the archive-wide limit, measured
        // on the bytes actually produced (the sizes declared in the archive can lie).
        let remaining = MAX_UNPACKED_BYTES.saturating_sub(total_unpacked);
        let content: Vec<u8> = match method {
            0 => payload.to_vec(),
            8 => {
                let dec = DeflateDecoder::new(payload);
                let mut buf = Vec::with_capacity(uncomp_size.min(4 * 1024 * 1024) as usize);
                dec.take(remaining + 1)
                    .read_to_end(&mut buf)
                    .map_err(|e| HostError::InstallError(format!("ZIP deflate error: {e}")))?;
                buf
            }
            other => {
                return Err(HostError::InstallError(format!(
                    "unsupported ZIP compression method {other} for '{raw_name}'"
                )));
            }
        };

        total_unpacked = total_unpacked.saturating_add(content.len() as u64);
        if total_unpacked > MAX_UNPACKED_BYTES {
            return Err(HostError::InstallError(
                "plugin archive exceeds maximum unpacked size (64 MiB) — exclude build folders like target/ or node_modules/, or install the packaged .glcode-plugin / plugin.toml directly".into(),
            ));
        }
        if content.len() as u64 != uncomp_size || crc32(&content) != expected_crc {
            return Err(HostError::InstallError(format!(
                "ZIP entry '{raw_name}' is corrupt (size or CRC-32 mismatch)"
            )));
        }

        let out_path = dest.join(rel);
        if let Some(p) = out_path.parent() {
            fs::create_dir_all(p).map_err(|e| HostError::Io(e.to_string()))?;
        }
        fs::write(&out_path, &content).map_err(|e| HostError::Io(e.to_string()))?;
    }

    Ok(())
}

/// CRC-32 (IEEE 802.3, as used by ZIP).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// ----------------------------------------------------------------------------------------
// Clean-room safe .tar.gz / .tgz extractor (flate2::GzDecoder + USTAR 512-byte headers)
// ----------------------------------------------------------------------------------------

fn extract_tar_gz_safe(gz_bytes: &[u8], dest: &Path) -> Result<(), HostError> {
    let dec = GzDecoder::new(gz_bytes);
    let mut tar_data = Vec::new();
    dec.take(MAX_UNPACKED_BYTES + 1)
        .read_to_end(&mut tar_data)
        .map_err(|e| HostError::InstallError(format!("gzip decode error: {e}")))?;
    if tar_data.len() as u64 > MAX_UNPACKED_BYTES {
        return Err(HostError::InstallError(
            "plugin archive exceeds maximum unpacked size (64 MiB) — exclude build folders like target/ or node_modules/, or install the packaged .glcode-plugin / plugin.toml directly".into(),
        ));
    }

    let mut pos = 0usize;
    let mut entries = 0usize;
    let mut total_unpacked = 0u64;

    while pos + 512 <= tar_data.len() {
        let hdr = &tar_data[pos..pos + 512];
        pos += 512;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        entries += 1;
        if entries > MAX_ARCHIVE_ENTRIES {
            return Err(HostError::InstallError(
                "TAR archive has too many entries".into(),
            ));
        }

        let name_raw = read_tar_str(&hdr[0..100]);
        let prefix = read_tar_str(&hdr[345..500]);
        let full_name = if prefix.is_empty() {
            name_raw
        } else {
            format!("{prefix}/{name_raw}")
        };
        let size_str = read_tar_str(&hdr[124..136]);
        let size = u64::from_str_radix(size_str.trim(), 8).unwrap_or(0) as usize;
        let typeflag = hdr[156];

        let data_end = pos
            .checked_add(size)
            .filter(|&e| e <= tar_data.len())
            .ok_or_else(|| HostError::InstallError("truncated TAR entry payload".into()))?;
        let payload = &tar_data[pos..data_end];
        let padded = size.div_ceil(512) * 512;
        pos = (pos + padded).min(tar_data.len());

        match typeflag {
            b'2' | b'1' => {
                return Err(HostError::InstallError(format!(
                    "links are not permitted in plugin archives: '{full_name}'"
                )));
            }
            b'5' => {
                let trimmed = full_name.trim_end_matches('/');
                if !trimmed.is_empty() && trimmed != "." {
                    let rel = sanitize_relative_path(trimmed)?;
                    fs::create_dir_all(dest.join(rel)).map_err(|e| HostError::Io(e.to_string()))?;
                }
            }
            b'0' | 0 => {
                total_unpacked = total_unpacked.saturating_add(size as u64);
                if total_unpacked > MAX_UNPACKED_BYTES {
                    return Err(HostError::InstallError(
                        "plugin archive exceeds maximum unpacked size (64 MiB) — exclude build folders like target/ or node_modules/, or install the packaged .glcode-plugin / plugin.toml directly".into(),
                    ));
                }
                let rel = sanitize_relative_path(&full_name)?;
                let out_path = dest.join(rel);
                if let Some(p) = out_path.parent() {
                    fs::create_dir_all(p).map_err(|e| HostError::Io(e.to_string()))?;
                }
                fs::write(&out_path, payload).map_err(|e| HostError::Io(e.to_string()))?;
            }
            // Skip PAX / GNU extended headers safely.
            _ => {}
        }
    }

    Ok(())
}

fn read_tar_str(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::PluginState;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "glcode-plugin-inst-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Minimal valid ZIP builder (STORE method) for unit tests.
    fn build_test_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut cd = Vec::new();
        for (name, data) in files {
            let local_off = buf.len() as u32;
            let nb = name.as_bytes();
            // Local file header
            buf.extend_from_slice(b"PK\x03\x04");
            buf.extend_from_slice(&20u16.to_le_bytes()); // version
            buf.extend_from_slice(&0u16.to_le_bytes()); // flags
            buf.extend_from_slice(&0u16.to_le_bytes()); // method = STORE
            buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
            buf.extend_from_slice(&0u16.to_le_bytes()); // mod date
            buf.extend_from_slice(&super::crc32(data).to_le_bytes());
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
            buf.extend_from_slice(nb);
            buf.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // STORE
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&super::crc32(data).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(nb);
        }
        let cd_off = buf.len() as u32;
        let cd_size = cd.len() as u32;
        buf.extend_from_slice(&cd);
        buf.extend_from_slice(b"PK\x05\x06");
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&(files.len() as u16).to_le_bytes());
        buf.extend_from_slice(&(files.len() as u16).to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_off.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    fn build_test_tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in files {
            let mut hdr = [0u8; 512];
            let nb = name.as_bytes();
            hdr[..nb.len()].copy_from_slice(nb);
            let size_oct = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[156] = b'0';
            tar.extend_from_slice(&hdr);
            tar.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            tar.resize(tar.len() + pad, 0);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    const SAMPLE_TOML: &str = r#"
id = "community.demo.hello"
name = "Hello Demo Plugin"
version = "1.0.0"
api_version = "0.1.0"
tier = "declarative"
description = "Demo declarative plugin installed from disk"
author = "Tester"
license = "MIT"

[[contributions.commands]]
id = "demo.hello"
title = "Say Hello"
category = "Demo"
"#;

    #[test]
    fn installs_from_toml_zip_targz_and_wasm_and_persists_reload_and_uninstall() {
        let root = temp_dir("all_formats");
        let store = root.join("store");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();

        let mut host = PluginHost::with_builtins().unwrap();
        let builtin_cnt = host.len();
        assert_eq!(builtin_cnt, 9);

        // 1. Install from standalone plugin.toml
        let toml_file = src.join("plugin.toml");
        fs::write(&toml_file, SAMPLE_TOML).unwrap();
        let id1 = install_plugin_from_file(&mut host, &store, &toml_file, false).unwrap();
        assert_eq!(id1, "community.demo.hello");
        assert_eq!(host.len(), builtin_cnt + 1);
        assert!(!host.get(&id1).unwrap().builtin);

        // Replacing fails when replace_existing == false, succeeds when true
        assert!(matches!(
            install_plugin_from_file(&mut host, &store, &toml_file, false),
            Err(HostError::AlreadyRegistered(_))
        ));
        install_plugin_from_file(&mut host, &store, &toml_file, true).unwrap();

        // 2. Install from .glcode-plugin (ZIP)
        let zip_toml = SAMPLE_TOML.replace("community.demo.hello", "community.zip.pack");
        let zip_bytes = build_test_zip(&[("my-pack/plugin.toml", zip_toml.as_bytes())]);
        let zip_file = src.join("pack.glcode-plugin");
        fs::write(&zip_file, &zip_bytes).unwrap();
        let id2 = install_plugin_from_file(&mut host, &store, &zip_file, false).unwrap();
        assert_eq!(id2, "community.zip.pack");

        // 3. Install from .tar.gz
        let tgz_toml = SAMPLE_TOML.replace("community.demo.hello", "community.tgz.pack");
        let tgz_bytes = build_test_tar_gz(&[("tgz-pack/plugin.toml", tgz_toml.as_bytes())]);
        let tgz_file = src.join("pack.tar.gz");
        fs::write(&tgz_file, &tgz_bytes).unwrap();
        let id3 = install_plugin_from_file(&mut host, &store, &tgz_file, false).unwrap();
        assert_eq!(id3, "community.tgz.pack");

        // 4. Install from standalone .wasm binary
        let minimal_wasm: Vec<u8> = vec![
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01,
            0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x08, 0x01, 0x04, b'p', b'i', b'n', b'g', 0x00,
            0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0b,
        ];
        let wasm_file = src.join("my_helper.wasm");
        fs::write(&wasm_file, &minimal_wasm).unwrap();
        let id4 = install_plugin_from_file(&mut host, &store, &wasm_file, false).unwrap();
        assert_eq!(id4, "local.wasm.my_helper");
        assert!(host.get(&id4).unwrap().wasm_info.is_some());

        // 5. Reject path traversal ZIP
        let evil_zip = build_test_zip(&[("../evil/plugin.toml", SAMPLE_TOML.as_bytes())]);
        let evil_file = src.join("evil.zip");
        fs::write(&evil_file, &evil_zip).unwrap();
        assert!(install_plugin_from_file(&mut host, &store, &evil_file, true).is_err());

        // 6. Fresh host reloads all built-ins + 4 user-installed plugins from store
        let mut reloaded = PluginHost::with_builtins().unwrap();
        let warns = load_installed_plugins(&mut reloaded, &store);
        assert!(warns.is_empty(), "warnings: {warns:?}");
        assert_eq!(reloaded.len(), builtin_cnt + 4);
        reloaded.apply_disabled_plugins(&["glcode.lang.java".into(), id2.clone()]);
        assert_eq!(
            reloaded.get("glcode.lang.java").unwrap().state,
            PluginState::Disabled
        );
        assert_eq!(reloaded.get(&id2).unwrap().state, PluginState::Disabled);

        // 7. Built-in plugin cannot be uninstalled; user plugin can be uninstalled cleanly
        assert!(matches!(
            uninstall_plugin_from_dir(&mut reloaded, &store, "glcode.lang.go"),
            Err(HostError::CannotUninstallBuiltin(_))
        ));
        uninstall_plugin_from_dir(&mut reloaded, &store, &id2).unwrap();
        assert!(reloaded.get(&id2).is_none());
        assert!(!store.join(plugin_dir_name(&id2)).exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn installs_deflate_zip_and_dot_prefixed_targz_and_external_process_plugin() {
        use flate2::write::DeflateEncoder;

        let root = temp_dir("deflate_and_ext");
        let store = root.join("store");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();

        // Build a real DEFLATE (method=8) ZIP archive for a Tier 3 ExternalProcess plugin.
        let ext_toml = r#"
id = "community.test.ext"
name = "Test External Plugin"
version = "0.1.0"
api_version = "0.1.0"
tier = "external_process"
entry = "my-ruby-helper"
license = "MIT"

[[capabilities]]
kind = "exec"
allowed_programs = ["my-ruby-helper"]
"#;
        let mut comp = DeflateEncoder::new(Vec::new(), Compression::default());
        comp.write_all(ext_toml.as_bytes()).unwrap();
        let compressed = comp.finish().unwrap();

        let name = b"plugin.toml";
        let mut zip = Vec::new();
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&8u16.to_le_bytes()); // DEFLATE
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&super::crc32(ext_toml.as_bytes()).to_le_bytes());
        zip.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(ext_toml.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(&compressed);

        let cd_off = zip.len() as u32;
        let mut cd = Vec::new();
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&8u16.to_le_bytes()); // DEFLATE
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&super::crc32(ext_toml.as_bytes()).to_le_bytes());
        cd.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(ext_toml.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(name);

        let cd_size = cd.len() as u32;
        zip.extend_from_slice(&cd);
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_off.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let zip_path = src.join("ext.glcode-plugin");
        fs::write(&zip_path, &zip).unwrap();

        let mut host = PluginHost::with_builtins().unwrap();
        let id = install_plugin_from_file(&mut host, &store, &zip_path, false).unwrap();
        assert_eq!(id, "community.test.ext");

        // Also test `./`-prefixed tar.gz (as produced by `tar -czf out.tar.gz .`)
        let tgz_bytes = build_test_tar_gz(&[("./plugin.toml", SAMPLE_TOML.as_bytes())]);
        let tgz_path = src.join("dot.tar.gz");
        fs::write(&tgz_path, &tgz_bytes).unwrap();
        let id2 = install_plugin_from_file(&mut host, &store, &tgz_path, false).unwrap();
        assert_eq!(id2, "community.demo.hello");

        // If the standalone Ruby & Rails plugin packages exist locally, verify every package installs!
        let ruby_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../glcode-plugin-ruby-rails");
        for rel in [
            "plugin.toml",
            "dist/glcode-plugin-ruby-rails-0.1.0.glcode-plugin",
            "dist/glcode-plugin-ruby-rails-0.1.0.tar.gz",
            "dist/glcode-plugin-ruby-rails-declarative-0.1.0.glcode-plugin",
            "dist/glcode-plugin-ruby-rails-declarative-0.1.0.tar.gz",
        ] {
            let p = ruby_dir.join(rel);
            if p.is_file() {
                let mut h = PluginHost::with_builtins().unwrap();
                let s = root.join(format!("s-{}", rel.replace(['/', '.'], "_")));
                install_plugin_from_file(&mut h, &s, &p, true)
                    .unwrap_or_else(|e| panic!("failed to install {}: {e}", p.display()));
            }
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_overlapping_zip_entries_and_bad_crc() {
        // Two central-directory entries sharing one local header.
        let mut zip = build_test_zip(&[("plugin.toml", b"id = \"x\"\n")]);
        let eocd = zip.len() - 22;
        let cd_off = u32::from_le_bytes(zip[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        let cd_size = u32::from_le_bytes(zip[eocd + 12..eocd + 16].try_into().unwrap()) as usize;
        let mut entry = zip[cd_off..cd_off + cd_size].to_vec();
        // Rename the duplicate so the path check passes.
        let name_pos = 46;
        entry[name_pos] = b'q';
        zip.splice(cd_off + cd_size..cd_off + cd_size, entry.iter().copied());
        let new_eocd = zip.len() - 22;
        zip[new_eocd + 8..new_eocd + 10].copy_from_slice(&2u16.to_le_bytes());
        zip[new_eocd + 10..new_eocd + 12].copy_from_slice(&2u16.to_le_bytes());
        zip[new_eocd + 12..new_eocd + 16].copy_from_slice(&((cd_size * 2) as u32).to_le_bytes());
        let dir = std::env::temp_dir().join(format!("glcode-zipbomb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let err = extract_zip_safe(&zip, &dir).unwrap_err();
        assert!(format!("{err:?}").contains("overlapping"), "{err:?}");

        // Corrupted payload: CRC mismatch is detected.
        let mut bad = build_test_zip(&[("plugin.toml", b"id = \"x\"\n")]);
        let payload_pos = 30 + "plugin.toml".len();
        bad[payload_pos] ^= 0xff;
        assert!(extract_zip_safe(&bad, &dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
