//! Format numbers on disk must be readable even when the rest of a record has changed.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

#[test]
fn only_an_objects_own_format_number_can_stop_startup() {
    for line in ["[2]", r#"{"nested":{"format":2}}"#, r#"{"format":2,"#] {
        NewerFormatError::check(Path::new("record"), line.as_bytes(), 1).unwrap();
    }
}

/// A file written in a format this build cannot read.
#[derive(Debug, Error)]
#[error(
    "cannot read {path:?}\n\
     why:   the file uses format {found}. This version of scry supports up to format {supported}.\n\
     next:  use the version of scry that wrote the file or a newer version"
)]
pub struct NewerFormatError {
    path: PathBuf,
    found: u64,
    supported: u64,
}

impl NewerFormatError {
    /// Checks only the top-level format number. An unmarked line uses the original layout.
    /// The file's own reader decides how to handle malformed or incomplete lines.
    pub fn check(path: &Path, line: &[u8], supported: u64) -> Result<(), Self> {
        #[derive(Deserialize)]
        struct Version {
            format: u64,
        }
        // Serde also accepts a one-field struct as an array, but [2] has no format key.
        if line.trim_ascii_start().starts_with(b"{")
            && let Ok(Version { format }) = serde_json::from_slice(line)
            && format > supported
        {
            return Err(Self {
                path: path.to_owned(),
                found: format,
                supported,
            });
        }
        Ok(())
    }
}
