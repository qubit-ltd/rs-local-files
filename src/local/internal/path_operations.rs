// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Private path and directory operations.

#[cfg(feature = "digest")]
mod parent_creation_error;
mod path_management;

pub(crate) use path_management::absolute_path;
pub(crate) use path_management::add_path_context;
#[cfg(test)]
pub(crate) use path_management::canonicalize_existing_prefix;
pub(crate) use path_management::canonicalize_existing_prefix_with_budget;
#[cfg(test)]
pub(crate) use path_management::clean_dir_path;
pub(crate) use path_management::ensure_parent_path;
pub(crate) use path_management::ensure_parent_path_with_budget;
#[cfg(test)]
pub(crate) use path_management::ensure_parent_path_with_sync_dirs;
pub(crate) use path_management::ensure_parent_path_with_sync_dirs_and_progress;
#[cfg(feature = "digest")]
pub(crate) use path_management::error_created_parent;
#[cfg(feature = "digest")]
pub(crate) use path_management::into_parent_creation_progress;
#[cfg(test)]
pub(crate) use path_management::remove_any_path;
#[cfg(feature = "digest")]
pub(crate) use path_management::with_parent_creation_progress;
