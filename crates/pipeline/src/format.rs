//! Format numbers on disk must be readable even when the rest of a record has changed.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

/// A file written in a format this build cannot read.
#[derive(Debug, Error)]
#[error("{path:?} uses format {found}, newer than {supported}")]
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
        if let Ok(Version { format }) = serde_json::from_slice(line)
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
