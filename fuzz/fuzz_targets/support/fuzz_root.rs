// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Owns a uniquely created scratch directory for filesystem fuzz targets.

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use qubit_atomic::atomic::primitive::AtomicU64;

const MAX_ROOT_ATTEMPTS: u64 = 16;
static NEXT_ROOT_ID: AtomicU64 = AtomicU64::const_new(0);

/// A uniquely created scratch directory removed on scope exit.
pub(crate) struct FuzzRoot {
    path: PathBuf,
}

impl FuzzRoot {
    /// Atomically creates one process-unique scratch directory.
    ///
    /// Returns `None` after a bounded sequence of collisions or ambient I/O
    /// failures so that environmental setup does not become a fuzz finding.
    pub(crate) fn create(label: &str) -> Option<Self> {
        // Resolve host aliases such as macOS /var before creating the fixture.
        let base = fs::canonicalize(std::env::temp_dir()).ok()?;
        let first_id = NEXT_ROOT_ID.relaxed().fetch_add(MAX_ROOT_ATTEMPTS);
        for offset in 0..MAX_ROOT_ATTEMPTS {
            let path = base.join(format!(
                "qubit-local-files-{label}-{}-{}",
                std::process::id(),
                first_id + offset,
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Some(Self { path }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// Returns the exclusively owned scratch-root path.
    #[must_use]
    #[inline]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FuzzRoot {
    /// Performs best-effort cleanup without converting host cleanup failures
    /// into library crash findings.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
