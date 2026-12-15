// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
#[cfg(feature = "digest")]
use std::path::Path;

#[cfg(feature = "digest")]
use crate::LocalResult;
use crate::LocalWriteOptions;
use crate::capability::LocalCapabilitySupport;
use crate::capability::LocalConditionalKind;
use crate::directory::LocalDirectoryHandle;
use crate::local_file_system_validation::validate_conditional_open;

impl LocalDirectoryHandle {
    /// Opens a conditional writer beneath this fixed directory authority.
    ///
    /// On Windows, `Content` is unsupported for rooted authorities and is
    /// rejected before creating a candidate.
    /// Mode, symlink-policy, scope, and capability checks happen before
    /// resolving the relative path or creating staging resources. Errors
    /// preserve the distinction between `InvalidOptions`, `Unsupported`,
    /// `RequirementNotMet`, and later path or native I/O failures.
    ///
    /// # Parameters
    /// - `relative`: Destination path resolved beneath this directory
    ///   authority.
    /// - `precondition`: Required absence or digest condition for publication.
    /// - `options`: Write mode and policy used to open the conditional writer.
    ///
    /// # Type Parameters
    /// - `D`: Digest algorithm used to check the content precondition.
    ///
    /// # Returns
    /// A writer that publishes only when the requested precondition still
    /// holds.
    ///
    /// # Errors
    /// Returns option, capability, requirement, path, resource, or native I/O
    /// errors; the specific kind distinguishes validation from later failures.
    #[cfg(feature = "digest")]
    pub fn open_conditional_writer<D: digest::Digest>(
        &self,
        relative: &Path,
        precondition: crate::options::LocalWritePrecondition<digest::Output<D>>,
        options: &LocalWriteOptions,
    ) -> LocalResult<crate::writer::LocalConditionalWriter<D>> {
        let kind = if matches!(&precondition, crate::options::LocalWritePrecondition::Absent) {
            LocalConditionalKind::Absent
        } else {
            LocalConditionalKind::Content
        };
        validate_conditional_open(
            self.filesystem().scope(),
            self.filesystem().capabilities(),
            self.filesystem().symlink_policy(),
            kind,
            options,
        )
        .map_err(|error| error.with_path(relative.to_path_buf()))?;
        self.filesystem()
            .open_conditional_writer(&self.checked(relative, true)?, precondition, options)
    }

    /// Reports whether this fixed authority can attempt the requested
    /// conditional publication protocol. Conditional publication requires
    /// the optional `digest` feature; builds without it always return
    /// `Unsupported`. This query performs no filesystem mutation and does not
    /// guarantee runtime filesystem support.
    ///
    /// # Parameters
    /// - `kind`: Conditional publication protocol to query.
    /// - `options`: Write mode and policy whose compatibility is checked.
    ///
    /// # Returns
    /// `CanAttempt` when the compiled implementation supports an attempt, or
    /// `Unsupported` when `digest` is disabled or the request is incompatible
    /// or unavailable.
    pub fn conditional_support(
        &self,
        kind: LocalConditionalKind,
        options: &LocalWriteOptions,
    ) -> LocalCapabilitySupport {
        if validate_conditional_open(
            self.filesystem().scope(),
            self.filesystem().capabilities(),
            self.filesystem().symlink_policy(),
            kind,
            options,
        )
        .is_err()
        {
            return LocalCapabilitySupport::Unsupported;
        }
        #[cfg(feature = "digest")]
        {
            LocalCapabilitySupport::CanAttempt
        }
        #[cfg(not(feature = "digest"))]
        {
            LocalCapabilitySupport::Unsupported
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LocalDirectoryHandle;
    use crate::LocalDurabilityRequirement;
    use crate::LocalFileSystem;
    use crate::LocalSymlinkPolicy;
    use crate::LocalWriteMode;
    use crate::LocalWriteOptions;
    use crate::capability::LocalCapabilitySupport;
    use crate::capability::LocalConditionalKind;
    use crate::options::LocalDirectoryOpenOptions;

    #[cfg(feature = "digest")]
    #[test]
    fn test_conditional_writer_publishes_beneath_directory_handle() {
        use std::io::Read;

        use qubit_io::Output;
        use sha2::Sha256;

        use crate::options::LocalWritePrecondition;

        let (directory, handle) = directory_handle(LocalSymlinkPolicy::Reject);
        let mut writer = handle
            .open_conditional_writer::<Sha256>(
                std::path::Path::new("published"),
                LocalWritePrecondition::Absent,
                &LocalWriteOptions::new(LocalWriteMode::CreateNew),
            )
            .expect("conditional writer should open beneath the handle");
        writer
            .write_fully(b"published content")
            .expect("candidate should accept bytes");
        let outcome = writer.commit().expect("absent target should accept publication");
        assert_eq!(18, outcome.write_outcome().bytes_written());

        let mut contents = Vec::new();
        std::fs::File::open(directory.path().join("published"))
            .expect("published file should exist")
            .read_to_end(&mut contents)
            .expect("published content should be readable");
        assert_eq!(b"published content", contents.as_slice());
    }

    fn directory_handle(symlink_policy: LocalSymlinkPolicy) -> (tempfile::TempDir, LocalDirectoryHandle) {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let path = std::fs::canonicalize(directory.path()).expect("temporary directory should canonicalize");
        let filesystem = LocalFileSystem::host().expect("host filesystem should be available");
        let handle = filesystem
            .open_directory_with_options(
                &path,
                &LocalDirectoryOpenOptions::new().with_symlink_policy(symlink_policy),
            )
            .expect("directory handle should open");
        (directory, handle)
    }

    #[test]
    fn test_conditional_support_rejects_follow_within_scope() {
        let (_directory, handle) = directory_handle(LocalSymlinkPolicy::FollowWithinScope);
        assert_eq!(
            LocalCapabilitySupport::Unsupported,
            handle.conditional_support(
                LocalConditionalKind::Absent,
                &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
            ),
        );
    }

    #[test]
    fn test_conditional_support_rejects_required_durability() {
        let (_directory, handle) = directory_handle(LocalSymlinkPolicy::Reject);
        let options = LocalWriteOptions::new(LocalWriteMode::CreateOrReplace)
            .with_durability(LocalDurabilityRequirement::Required);
        let support = handle.conditional_support(LocalConditionalKind::Absent, &options);
        #[cfg(not(feature = "digest"))]
        assert_eq!(LocalCapabilitySupport::Unsupported, support);
        #[cfg(all(feature = "digest", windows))]
        assert_eq!(LocalCapabilitySupport::Unsupported, support);
        #[cfg(all(feature = "digest", not(windows)))]
        assert_eq!(LocalCapabilitySupport::CanAttempt, support);
    }

    #[test]
    fn test_conditional_support_for_legal_reject_handle() {
        let (_directory, handle) = directory_handle(LocalSymlinkPolicy::Reject);
        let support = handle.conditional_support(
            LocalConditionalKind::Absent,
            &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
        );
        #[cfg(feature = "digest")]
        assert_eq!(LocalCapabilitySupport::CanAttempt, support);
        #[cfg(not(feature = "digest"))]
        assert_eq!(LocalCapabilitySupport::Unsupported, support);
    }
}
