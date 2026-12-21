//! Small file-system helpers for crash-safe writes.

use std::fs;
use std::io;
use std::path::Path;

/// `fsync`s a directory so a rename or a new file in it survives a crash (a no-op where the
/// platform cannot open directories).
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

/// Total size of the regular files directly in a directory.
pub(crate) fn dir_size(dir: &Path) -> u64 {
    fs::read_dir(dir).map_or(0, |entries| {
        entries
            .filter_map(Result::ok)
            .filter_map(|e| e.metadata().ok())
            .filter(fs::Metadata::is_file)
            .map(|m| m.len())
            .sum()
    })
}
