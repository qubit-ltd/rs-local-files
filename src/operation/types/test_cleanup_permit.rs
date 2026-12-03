// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// Holds one executor cleanup slot for deterministic admission tests.
#[doc(hidden)]
pub struct TestCleanupPermit {
    /// Retains the executor cleanup slot until the test releases this wrapper.
    pub(crate) _permit: super::super::internal::permits::Permit,
}
