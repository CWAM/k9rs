//! Output directory shared by the release-asset tasks (`completions`, `man`).

use std::path::PathBuf;

/// `$CARGO_TARGET_DIR/dist-assets`, or `<workspace>/target/dist-assets` when the
/// variable is unset. The directory is created if it is missing.
pub fn dir() -> std::io::Result<PathBuf> {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target"),
        PathBuf::from,
    );
    let dir = target.join("dist-assets");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
