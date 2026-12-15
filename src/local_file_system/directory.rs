// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Stateful Host or Rooted local filesystem service.

use super::HostLocalFileSystem;
use super::LocalCreateDirectoryOptions;
use super::LocalCreateDirectoryOutcome;
use super::LocalDeleteOptions;
use super::LocalDeleteOutcome;
use super::LocalDirectoryWalker;
use super::LocalFileError;
use super::LocalFileErrorKind;
use super::LocalFileOperation;
use super::LocalFileSystem;
use super::LocalListOptions;
use super::LocalNamespace;
use super::LocalResult;
use super::Path;
use super::operation_error;
use super::operation_failure_path;
use super::reject_directory_qualified_file;
use super::resolve_operation_path;
use super::validate_list_options;
use super::with_current_directory;

impl LocalFileSystem {
    /// Opens a directory walker using this instance's default list options.
    ///
    /// Returns the walker or opening error described by
    /// [`Self::list_with_options`].
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to enumerate.
    ///
    /// # Errors
    ///
    /// Returns path-resolution or initial directory-open errors.
    #[inline]
    pub fn list(&self, path: &Path) -> LocalResult<LocalDirectoryWalker> {
        self.list_with_options(path, &self.defaults.list)
    }

    /// Opens a walker using one complete explicit options value.
    ///
    /// Returns path-resolution, invalid-option, or initial directory-open
    /// errors. The returned walker owns traversal state; subsequent I/O and
    /// budget failures are yielded during iteration.
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to enumerate.
    /// * `options` — complete listing policy for opening and traversing it.
    ///
    /// # Errors
    ///
    /// Returns path-resolution, invalid-option, or initial directory-open
    /// errors. Later traversal failures are yielded by the walker.
    #[inline]
    pub fn list_with_options(&self, path: &Path, options: &LocalListOptions) -> LocalResult<LocalDirectoryWalker> {
        self.list_with_options_started_at(path, options, super::Instant::now())
    }

    /// Opens a walker using a caller-supplied operation start instant.
    ///
    /// The instant is captured by the public facade before path binding so a
    /// configured deadline includes validation and resolution work.
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to enumerate.
    /// * `options` — complete listing policy.
    /// * `started_at` — instant used to account for the operation deadline.
    pub(crate) fn list_with_options_started_at(
        &self,
        path: &Path,
        options: &LocalListOptions,
        started_at: super::Instant,
    ) -> LocalResult<LocalDirectoryWalker> {
        validate_list_options(self.scope(), self.symlink_policy, options, Some(path))
            .map_err(|error| with_current_directory(error, self.current_directory.virtual_path()))?;
        let resolver = self.resolver_for(path, LocalFileOperation::List)?;
        let resolved = resolve_operation_path(&resolver, path, LocalFileOperation::List)?;
        if let Some(deadline) = options.deadline()
            && started_at.elapsed() >= deadline
        {
            return Err(with_current_directory(
                LocalFileError::from_io(
                    LocalFileOperation::List,
                    Some(resolved.namespace_absolute().to_path_buf()),
                    None,
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "local operation deadline exceeded"),
                ),
                resolver.current_directory(),
            ));
        }
        match &self.core.namespace {
            LocalNamespace::Host => HostLocalFileSystem::list_with_policy(
                resolved.authority_relative(),
                options,
                self.symlink_policy,
                started_at,
            ),
            LocalNamespace::Rooted(rooted) => rooted.list(
                resolved.authority_relative(),
                resolved.namespace_absolute(),
                options,
                self.symlink_policy,
                started_at,
            ),
        }
        .map(|walker| walker.bind_current_directory(resolver.current_directory().map(Path::to_path_buf)))
        .map_err(|error| {
            operation_error(
                error,
                LocalFileOperation::List,
                resolved.namespace_absolute(),
                None,
                resolver.current_directory(),
            )
        })
    }

    /// Creates a directory using this instance's default options.
    ///
    /// Returns the creation outcome or error described by
    /// [`Self::create_directory_with_options`].
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to create.
    ///
    /// # Errors
    ///
    /// Returns path-resolution, conflict, type, or native creation errors.
    #[inline]
    pub fn create_directory(&self, path: &Path) -> LocalResult<LocalCreateDirectoryOutcome> {
        self.create_directory_with_options(path, &self.defaults.create_directory)
    }

    /// Creates a directory using one complete explicit options value.
    ///
    /// The outcome reports whether the requested directory was created.
    /// `exists_ok` accepts an existing real directory, including the scope
    /// root. Returns resolution, conflict, type, or native creation errors.
    /// Recursive creation may leave ancestors behind after a later failure;
    /// inspect the error's effect state.
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to create.
    /// * `options` — creation and existing-directory policy.
    ///
    /// # Errors
    ///
    /// Returns path-resolution, conflict, type, or native creation errors.
    pub fn create_directory_with_options(
        &self,
        path: &Path,
        options: &LocalCreateDirectoryOptions,
    ) -> LocalResult<LocalCreateDirectoryOutcome> {
        let resolver = self.resolver_for(path, LocalFileOperation::CreateDirectory)?;
        let resolved = resolve_operation_path(&resolver, path, LocalFileOperation::CreateDirectory)?;
        if self.is_root_operand(&resolved) {
            if options.exists_ok() {
                return Ok(LocalCreateDirectoryOutcome::new(false));
            }
            let error = LocalFileError::new(LocalFileErrorKind::AlreadyExists, LocalFileOperation::CreateDirectory)
                .with_path(resolved.namespace_absolute().to_path_buf());
            return Err(with_current_directory(error, resolver.current_directory()));
        }
        match &self.core.namespace {
            LocalNamespace::Host => HostLocalFileSystem::create_directory_with_policy(
                resolved.authority_relative(),
                options,
                self.symlink_policy,
            ),
            LocalNamespace::Rooted(rooted) => {
                rooted.create_directory(resolved.authority_relative(), options, self.symlink_policy)
            }
        }
        .map_err(|error| {
            let error = if error.effect_state().is_none() {
                error.with_effect_state(crate::error::LocalFileEffectState::Unchanged)
            } else {
                error
            };
            let path = operation_failure_path(&error, self.scope(), resolved.namespace_absolute());
            operation_error(
                error,
                LocalFileOperation::CreateDirectory,
                &path,
                None,
                resolver.current_directory(),
            )
        })
    }

    /// Deletes a non-directory entry using this instance's default options.
    ///
    /// Returns the deletion outcome or error described by
    /// [`Self::delete_file_with_options`].
    ///
    /// # Parameters
    ///
    /// * `path` — non-directory entry path to remove.
    ///
    /// # Errors
    ///
    /// Returns path, type, requirement, budget, or native deletion errors.
    #[inline]
    pub fn delete_file(&self, path: &Path) -> LocalResult<LocalDeleteOutcome> {
        self.delete_file_with_options(path, &self.defaults.delete)
    }

    /// Deletes a non-directory entry using complete explicit options.
    ///
    /// Removes a final symbolic link itself, including a link to a directory.
    /// Returns path, type, requirement, budget, or native deletion errors.
    /// The scope root and directory-qualified operands are rejected.
    /// `missing_ok` controls whether an absent entry is a successful no-op.
    ///
    /// # Parameters
    ///
    /// * `path` — non-directory entry path to remove.
    /// * `options` — deletion and missing-entry policy.
    ///
    /// # Errors
    ///
    /// Returns path, type, requirement, budget, or native deletion errors.
    pub fn delete_file_with_options(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
    ) -> LocalResult<LocalDeleteOutcome> {
        let resolver = self.resolver_for(path, LocalFileOperation::DeleteFile)?;
        let resolved = resolve_operation_path(&resolver, path, LocalFileOperation::DeleteFile)?;
        self.reject_root_operand(&resolved, LocalFileOperation::DeleteFile, resolver.current_directory())?;
        reject_directory_qualified_file(&resolved, LocalFileOperation::DeleteFile, resolver.current_directory())?;
        match &self.core.namespace {
            LocalNamespace::Host => HostLocalFileSystem::delete_file_with_policy(
                resolved.authority_relative(),
                options,
                self.symlink_policy,
            ),
            LocalNamespace::Rooted(rooted) => {
                rooted.delete_file(resolved.authority_relative(), options, self.symlink_policy)
            }
        }
        .map_err(|error| {
            operation_error(
                error,
                LocalFileOperation::DeleteFile,
                resolved.namespace_absolute(),
                None,
                resolver.current_directory(),
            )
        })
    }

    /// Deletes a directory using this instance's default options.
    ///
    /// Returns the deletion outcome or error described by
    /// [`Self::delete_directory_with_options`].
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to remove.
    ///
    /// # Errors
    ///
    /// Returns resolution, type, requirement, budget, enumeration, or native
    /// removal errors.
    #[inline]
    pub fn delete_directory(&self, path: &Path) -> LocalResult<LocalDeleteOutcome> {
        self.delete_directory_with_options(path, &self.defaults.delete)
    }

    /// Deletes a directory using complete explicit options.
    ///
    /// Requires a real directory and rejects final symbolic links and the
    /// scope root. Without recursion the directory must be empty.
    /// `missing_ok` controls absence. Returns resolution, type, requirement,
    /// budget, enumeration, or native removal errors. Recursive deletion is
    /// not transactional; inspect the error's effect state after failure.
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to remove.
    /// * `options` — recursion, deadline, and missing-entry policy.
    ///
    /// # Errors
    ///
    /// Returns resolution, type, requirement, budget, enumeration, or native
    /// removal errors.
    pub fn delete_directory_with_options(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
    ) -> LocalResult<LocalDeleteOutcome> {
        self.delete_directory_with_options_started_at(path, options, super::Instant::now())
    }

    /// Deletes a directory with an explicitly captured operation start time.
    ///
    /// The captured time keeps deadline enforcement deterministic for callers
    /// that need to inject or reuse the beginning of an operation.
    ///
    /// # Parameters
    ///
    /// * `path` — directory path to remove.
    /// * `options` — recursion, deadline, and missing-entry policy.
    /// * `started_at` — instant from which the operation deadline is measured.
    fn delete_directory_with_options_started_at(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
        started_at: super::Instant,
    ) -> LocalResult<LocalDeleteOutcome> {
        let resolver = self.resolver_for(path, LocalFileOperation::DeleteDirectory)?;
        let resolved = resolve_operation_path(&resolver, path, LocalFileOperation::DeleteDirectory)?;
        self.reject_root_operand(
            &resolved,
            LocalFileOperation::DeleteDirectory,
            resolver.current_directory(),
        )?;
        if options
            .deadline()
            .is_some_and(|deadline| started_at.elapsed() >= deadline)
        {
            return Err(with_current_directory(
                LocalFileError::from_io(
                    LocalFileOperation::DeleteDirectory,
                    Some(resolved.namespace_absolute().to_path_buf()),
                    None,
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "local operation deadline exceeded"),
                ),
                resolver.current_directory(),
            ));
        }
        match &self.core.namespace {
            LocalNamespace::Host => HostLocalFileSystem::delete_directory_with_policy(
                resolved.authority_relative(),
                options,
                self.symlink_policy,
                started_at,
            ),
            LocalNamespace::Rooted(rooted) => {
                rooted.delete_directory(resolved.authority_relative(), options, self.symlink_policy, started_at)
            }
        }
        .map_err(|error| {
            let path = operation_failure_path(&error, self.scope(), resolved.namespace_absolute());
            operation_error(
                error,
                LocalFileOperation::DeleteDirectory,
                &path,
                None,
                resolver.current_directory(),
            )
        })
    }
}
