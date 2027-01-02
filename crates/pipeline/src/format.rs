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
#[error("cannot read {path:?}")]
pub struct NewerFormatError {
    /// The file.
    pub path: PathBuf,
    /// Its format, which this build is too old for.
    #[source]
    pub format: UnsupportedFormatError,
}

/// The format number that stopped the read.
#[derive(Clone, Debug, Error)]
#[error("the file uses format {found}. This version of scry supports up to format {supported}.")]
pub struct UnsupportedFormatError {
    /// The file's format.
    pub found: u64,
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
                format: UnsupportedFormatError {
                    found: format,
                    supported,
                },
            });
        }
        Ok(())
    }
}
