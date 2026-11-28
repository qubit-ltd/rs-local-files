// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Identity retained for an active rooted copy directory.

use crate::rooted::Metadata;
use crate::rooted::Path;

/// An active source directory paired with identity from its retained reader.
pub(super) struct ActiveSource {
    /// Diagnostic and cycle-detection coordinate.
    pub(super) path: Path,
    /// Native identity captured from the directory reader's open handle.
    pub(super) metadata: Metadata,
}
