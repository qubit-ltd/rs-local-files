// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use crate::LocalFileError;
use crate::LocalTempAccessState;
use crate::LocalTempFile;

/// Failure while sealing, retaining the temporary resource for recovery.
///
/// The original [`LocalFileError`] is available through [`Self::cause`] and
/// the standard error source chain. The retained temporary file remains owned
/// by this error until it is extracted with [`Self::into_resource`] or the
/// error is dropped.
///
/// # Examples
///
/// Preserve the resource owner if explicit cleanup fails:
///
/// ```
/// use qubit_local_files::LocalFileError;
/// use qubit_local_files::LocalTempFile;
/// use qubit_local_files::error::LocalTempSealError;
///
/// fn cleanup_after_seal_failure(
///     failure: LocalTempSealError,
/// ) -> Result<(), (LocalFileError, LocalTempFile)> {
///     let _observed_access = failure.access_state();
///     let mut resource = failure.into_resource();
///     match resource.cleanup() {
///         Ok(()) => Ok(()),
///         Err(error) => Err((error, resource)),
///     }
/// }
/// ```
#[must_use = "inspect the sealing failure or recover its retained temporary file"]
#[derive(Debug)]
pub struct LocalTempSealError {
    /// Original sealing failure, including the retained temporary-file recovery
    /// owner.
    cause: LocalFileError,
    /// Access state observed when sealing failed; it does not consume the
    /// retained owner.
    access_state: LocalTempAccessState,
}

impl LocalTempSealError {
    /// Pairs the sealing cause with the access state observed by the sealing
    /// operation.
    ///
    /// The cause must retain the temporary-file recovery owner so callers can
    /// recover it.
    ///
    /// # Parameters
    ///
    /// * `cause` — the sealing failure that retains the temporary file.
    /// * `access_state` — the access state observed when sealing failed.
    pub(crate) const fn new(cause: LocalFileError, access_state: LocalTempAccessState) -> Self {
        Self { cause, access_state }
    }

    /// Returns the sealing failure.
    ///
    /// This is a borrow; inspecting the cause does not consume the retained
    /// temporary file.
    pub fn cause(&self) -> &LocalFileError {
        &self.cause
    }

    /// Returns the resource owner for recovery or cleanup.
    ///
    /// This consumes the error and transfers its retained file owner.
    pub fn into_resource(self) -> LocalTempFile {
        self.into_parts().2
    }

    /// Splits the primary sealing error, observed access state, and retained
    /// file owner so an adapter can preserve both the diagnostic and recovery
    /// responsibility.
    pub fn into_parts(self) -> (LocalFileError, LocalTempAccessState, LocalTempFile) {
        let Self { cause, access_state } = self;
        let (cause, recovery) = cause.into_temp_recovery_parts();
        let resource = recovery
            .and_then(crate::temp::types::LocalTempRecovery::into_file)
            .expect("seal failure retains its temporary file");
        (cause, access_state, resource)
    }

    /// Returns the access state established when sealing failed.
    pub const fn access_state(&self) -> LocalTempAccessState {
        self.access_state
    }
}

impl std::fmt::Display for LocalTempSealError {
    /// Formats a concise sealing-failure message followed by the underlying
    /// cause.
    ///
    /// # Parameters
    ///
    /// * `formatter` — the destination formatter supplied by the formatting
    ///   framework.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "temporary file sealing failed: {}", self.cause)
    }
}

impl std::error::Error for LocalTempSealError {
    /// Exposes the original filesystem error as the standard error-chain
    /// source.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as StdError;
    use std::io;

    use super::LocalTempSealError;
    use crate::LocalFileError;
    use crate::LocalTempAccessState;
    use crate::error::LocalFileOperation;

    #[test]
    fn test_seal_error_exposes_structured_cause_as_source() {
        let cause = LocalFileError::from_io(LocalFileOperation::Commit, None, None, io::Error::other("seal cause"));
        let error = LocalTempSealError::new(cause, LocalTempAccessState::Writable);

        let source = StdError::source(&error).expect("seal error should expose its cause");
        assert!(source.to_string().contains("seal cause"));
        assert!(
            source
                .downcast_ref::<LocalFileError>()
                .is_some_and(|source| std::ptr::eq(source, error.cause()))
        );
    }
}
