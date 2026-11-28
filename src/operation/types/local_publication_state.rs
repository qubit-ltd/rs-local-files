// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

/// Whether an operation published its requested destination.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LocalPublicationState {
    /// No publication fact has been recorded.
    #[default]
    NotPublished,
    /// Publication completed.
    Published,
    /// Publication was partial or its result could not be established.
    Unknown,
}
