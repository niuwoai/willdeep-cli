//! ZIP input is untrusted. Inspect the entire index before writing to the
//! caller's private staging directory. Publication and cleanup belong to the
//! installer, so a bad final CRC can never replace the active package.
use std::collections::HashSet;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use willdeep_core::plugin::package::{MAX_FILE_BYTES, MAX_PACKAGE_BYTES};
use zip::ZipArchive;

use super::{MAX_ZIP_BYTES, github::TOO_LARGE};

pub(super) const INVALID: &str = "plugin_zip_invalid";
pub(super) const MISSING: &str = "plugin_manifest_missing";
pub(super) const MULTIPLE: &str = "plugin_multiple_packages";
const MAX_ENTRIES: usize = 4096;
const MANIFEST: &str = ".codex-plugin/plugin.json";

pub(super) fn extract(bytes: &[u8], empty_dir: &Path) -> Result<PathBuf> {
    ensure!(bytes.len() <= MAX_ZIP_BYTES, TOO_LARGE);
    ensure!(
        empty_dir.symlink_metadata().context(INVALID)?.is_dir()
            && fs::read_dir(empty_dir).context(INVALID)?.next().is_none(),
        INVALID
    );
    let mut zip = ZipArchive::new(Cursor::new(bytes)).context(INVALID)?;
    ensure!(zip.len() <= MAX_ENTRIES, TOO_LARGE);
    // Disallow duplicate names, overlapping entries and differences between
    // the central directory and the local headers.
    zip.validate_header_consistency().context(INVALID)?;

    let mut entries = Vec::new();
    let mut paths = HashSet::new();
    let mut root = None;
    let mut remaining = MAX_PACKAGE_BYTES;
    for index in 0..zip.len() {
        let entry = zip.by_index_data(index).context(INVALID)?;
        let mode = entry.unix_mode().unwrap_or(0);
        let kind = mode & 0o170000;
        let expected = if entry.is_dir() { 0o040000 } else { 0o100000 };
        ensure!(
            !entry.encrypted() && !entry.is_symlink() && (kind == 0 || kind == expected),
            INVALID
        );
        ensure!(entry.size() <= MAX_FILE_BYTES, TOO_LARGE);
        remaining = remaining.checked_sub(entry.size()).context(TOO_LARGE)?;
        ensure!(!entry.is_dir() || entry.size() == 0, INVALID);

        // enclosed_name normalizes away some prefixes and internal "..".
        // Reject these in the original name before using the normalized path.
        let name = entry.name().context(INVALID)?;
        ensure!(
            !name.starts_with('/')
                && !name.contains(['\\', ':'])
                && !name.chars().any(char::is_control)
                && !name.split('/').any(|part| part == ".."),
            INVALID
        );
        let path = entry.enclosed_name().context(INVALID)?;
        if path.as_os_str().is_empty() && entry.is_dir() {
            continue;
        }
        ensure!(
            !path.as_os_str().is_empty() && path.components().count() <= 32,
            INVALID
        );
        if path.iter().any(|part| {
            matches!(
                part.to_str(),
                Some("__MACOSX" | ".DS_Store" | ".git" | "node_modules" | ".cache")
            ) || part.to_string_lossy().starts_with("._")
        }) {
            continue;
        }
        ensure!(paths.insert(path.to_string_lossy().to_lowercase()), INVALID);
        if !entry.is_dir() && path.ends_with(MANIFEST) {
            ensure!(root.is_none(), MULTIPLE);
            root = Some(
                path.parent()
                    .and_then(Path::parent)
                    .context(INVALID)?
                    .to_owned(),
            );
        }
        entries.push((index, path));
    }

    // A GitHub source ZIP may wrap the plugin in a branch folder or a repo
    // subdirectory. Never install unrelated files above the single manifest.
    let root = root.context(MISSING)?;
    for (index, path) in entries {
        if !path.starts_with(&root) {
            continue;
        }
        let entry = zip.by_index(index).context(INVALID)?;
        let destination = empty_dir.join(path);
        if entry.is_dir() {
            fs::create_dir_all(destination).context(INVALID)?;
            continue;
        }
        fs::create_dir_all(destination.parent().context(INVALID)?).context(INVALID)?;
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let executable = entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
            options.mode(if executable { 0o700 } else { 0o600 });
        }
        let mut file = options.open(destination).context(INVALID)?;
        // Bound actual inflation independently of the advertised sizes. Read
        // to EOF for the checksum, failing if a single extra byte is emitted.
        let size = entry.size();
        let written = io::copy(&mut entry.take(size + 1), &mut file).context(INVALID)?;
        ensure!(written == size, INVALID);
    }
    Ok(empty_dir.join(root))
}

#[cfg(test)]
mod tests;
