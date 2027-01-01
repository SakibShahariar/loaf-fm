//! Shared safe archive extraction helpers for both frontends.

use crate::{archive, fsops};
use crate::archive::ArchiveError;
use crate::message::{Message, MessageKey};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_EXTRACT_ID: AtomicU64 = AtomicU64::new(1);

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string())
}

/// Extract to a private staging directory first, then move each top-level
/// result into the destination without overwriting existing files. This keeps
/// traversal/symlink tricks contained and makes partial success explicit.
pub fn extract_safely(
    archive_path: &Path,
    parent: &Path,
    into_subfolder: bool,
    password: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<PathBuf>, Option<String>), ArchiveError> {
    let id = NEXT_EXTRACT_ID.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!(".loaf-extract-{}-{id}", std::process::id()));
    if let Err(error) = archive::extract(archive_path, &staging, password, cancelled) {
        let _ = fsops::remove_tree(&staging);
        return Err(error);
    }
    let entries: Vec<PathBuf> = std::fs::read_dir(&staging)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    let mut created = Vec::new();
    let mut failed: Option<String> = None;
    let mut place = |from: &Path, name: &str| match fsops::place_unique(from, parent, name) {
        Ok(to) => created.push(to),
        Err(error) => {
            failed.get_or_insert(
                Message::key(MessageKey::OutcomeItemFailed)
                    .text(name.to_string())
                    .text(error.to_string())
                    .to_string(),
            );
        }
    };
    if into_subfolder && !(entries.len() == 1 && entries[0].is_dir()) {
        place(&staging, &archive::base_name(archive_path));
    } else {
        for entry in &entries {
            place(entry, &file_name(entry));
        }
    }
    let _ = fsops::remove_tree(&staging);
    if let Err(error) = fsops::sync_filesystem(parent) {
        failed.get_or_insert(
            Message::key(MessageKey::OutcomeItemFailed)
                .text(file_name(parent))
                .text(error.to_string())
                .to_string(),
        );
    }
    Ok((created, failed))
}
