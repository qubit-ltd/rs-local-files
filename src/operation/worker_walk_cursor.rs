// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::path::PathBuf;

/// Native directory iterator and its single deferred path lookahead.
///
/// The walker's 512 KiB byte reservation covers one batch of up to
/// `LOCAL_WALK_BATCH_BYTES` and this one lookahead, also up to that limit.
pub(super) struct WorkerWalkCursor {
    /// Worker-owned native directory iterator, absent after end-of-stream.
    pub(super) walker: Option<crate::LocalDirectoryWalker>,
    /// The one entry that did not fit in the previous batch's byte budget.
    /// Its encoded size is bounded by `LOCAL_WALK_BATCH_BYTES`.
    pub(super) pending_entry: Option<PathBuf>,
    /// Iterator error deferred until a successful prefix is delivered.
    pub(super) pending_error: Option<std::io::Error>,
}
