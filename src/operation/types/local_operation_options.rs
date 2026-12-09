// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// Per-operation upper bounds for resources retained by one operation.
///
/// `None` inherits the corresponding executor-wide limit. An applicable
/// `Some` value may tighten, but cannot exceed, that executor limit. Zero or
/// an invalid applicable limit causes submission rejection. The
/// `max_disk_bytes` field applies to staged-tree publication; reads and
/// metadata operations do not use it. These limits do not reserve capacity by
/// themselves: accepted operations also compete for the shared executor pools.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LocalOperationOptions {
    /// Maximum owned payload bytes this operation may retain, if overridden.
    pub max_owned_bytes: Option<usize>,
    /// Maximum native handles this operation may retain, if overridden.
    pub max_open_handles: Option<usize>,
    /// Maximum temporary disk bytes reserved by staged-tree publication, if
    /// overridden.
    ///
    /// This field does not limit reads or metadata operations. For staged-tree
    /// publication, `Some` must be nonzero, no greater than the executor limit,
    /// and large enough for the complete staged tree.
    pub max_disk_bytes: Option<u64>,
}
