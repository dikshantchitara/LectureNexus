//! Optional copies of the notes in other apps. Off until the user sets them up.

pub mod credentials;
pub mod notion;

use anyhow::{Context, Result, ensure};
use std::path::Path;

/// Copies a note into another folder (an Obsidian vault, a synced drive), keeping its channel
/// folder.
pub fn copy_to_folder(target: &Path, root: &Path, note: &Path) -> Result<()> {
    ensure!(target.is_dir(), "The connected folder {} does not exist", target.display());
    let copy = target.join("LectureNexus").join(note.strip_prefix(root)?);
    std::fs::create_dir_all(copy.parent().unwrap_or(target))?;
    std::fs::copy(note, &copy).with_context(|| format!("Cannot write {}", copy.display()))?;
    Ok(())
}
