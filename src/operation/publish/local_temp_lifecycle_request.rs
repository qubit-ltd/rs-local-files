// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use super::super::temp::LocalTempFileAccess;
use super::LocalTempLifecycleCommand;

/// Owned temporary-resource lifecycle request.
pub struct LocalTempLifecycleRequest {
    /// Access token that identifies and retains the managed resource.
    pub access: LocalTempFileAccess,
    /// Transition serialized by the local worker.
    pub command: LocalTempLifecycleCommand,
}
