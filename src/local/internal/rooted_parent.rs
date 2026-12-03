// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Open rooted parent descriptors and their pending durability work.
// Private behavior is covered through public integration tests.

use std::ffi::CString;
use std::fs::File;
use std::io;

/// An opened rooted destination parent and its pending durability work.
#[must_use = "rooted parent descriptors must be consumed by the requested operation"]
#[derive(Debug)]
pub(in crate::local) struct RootedParent {
    /// Final destination parent directory.
    directory: File,
    /// Final destination entry name.
    final_name: CString,
    /// Parents whose newly created child entries require synchronization.
    parent_dirs_to_sync: Vec<File>,
    /// Whether this call created at least one parent component.
    created_parent: bool,
}

impl RootedParent {
    /// Creates a rooted parent result.
    ///
    /// # Parameters
    ///
    /// * `directory` - Final destination parent descriptor.
    /// * `final_name` - Final destination entry name.
    /// * `parent_dirs_to_sync` - Ancestor descriptors ordered shallowest to
    ///   deepest.
    ///
    /// # Returns
    ///
    /// A rooted parent result retaining all required descriptors.
    #[inline]
    pub(in crate::local) fn new(
        directory: File,
        final_name: CString,
        parent_dirs_to_sync: Vec<File>,
        created_parent: bool,
    ) -> Self {
        Self {
            directory,
            final_name,
            parent_dirs_to_sync,
            created_parent,
        }
    }

    pub(in crate::local) const fn created_parent(&self) -> bool {
        self.created_parent
    }

    /// Decomposes this result into its owned descriptors and final name.
    ///
    /// # Returns
    ///
    /// The final parent, final entry name, and ancestor descriptors ordered
    /// shallowest to deepest.
    #[must_use = "the rooted parent descriptors, final name, and durability work must all be retained"]
    #[inline]
    pub(in crate::local) fn into_parts(self) -> (File, CString, Vec<File>) {
        (self.directory, self.final_name, self.parent_dirs_to_sync)
    }
}

/// Marker retained when descriptor-relative parent creation partially succeeds.
#[derive(Debug)]
pub(crate) struct RootedParentCreationError {
    source: io::Error,
}

impl RootedParentCreationError {
    pub(crate) fn wrap(source: io::Error) -> io::Error {
        io::Error::new(source.kind(), Self { source })
    }

    pub(crate) fn contains(error: &io::Error) -> bool {
        let mut source: Option<&(dyn std::error::Error + 'static)> = error
            .get_ref()
            .map(|source| source as &(dyn std::error::Error + 'static));
        while let Some(current) = source {
            if current.is::<Self>() {
                return true;
            }
            source = current.source();
        }
        false
    }
}

impl std::fmt::Display for RootedParentCreationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(formatter)
    }
}

impl std::error::Error for RootedParentCreationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}
