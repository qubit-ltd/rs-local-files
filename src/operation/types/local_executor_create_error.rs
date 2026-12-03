// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use super::LocalExecutorConfigError;
/// Failure to create the local worker group.
#[derive(Debug)]
pub enum LocalExecutorCreateError {
    /// The supplied configuration contains a zero capacity.
    InvalidConfig(
        /// Configuration validation failure containing the rejected limit.
        LocalExecutorConfigError,
    ),
    /// Worker resources could not be prepared or a worker thread could not be
    /// started.
    WorkerStart(
        /// Resource-preparation or operating-system error returned during
        /// worker startup.
        std::io::Error,
    ),
}

impl std::fmt::Display for LocalExecutorCreateError {
    /// Formats this executor creation failure.
    /// # Parameters
    /// - `formatter` — destination formatter for the error message.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfig(error) => {
                write!(formatter, "invalid local executor config: {error:?}")
            }
            Self::WorkerStart(error) => {
                write!(formatter, "failed to start local I/O worker: {error}")
            }
        }
    }
}

impl std::error::Error for LocalExecutorCreateError {
    /// Returns the worker-start I/O error, if this failure has one.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidConfig(_) => None,
            Self::WorkerStart(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::LocalExecutorConfigError;
    use super::LocalExecutorCreateError;

    #[test]
    fn test_invalid_configuration_display_has_no_source() {
        let error = LocalExecutorCreateError::InvalidConfig(LocalExecutorConfigError::ZeroWorkers);

        assert_eq!(error.to_string(), "invalid local executor config: ZeroWorkers");
        assert!(Error::source(&error).is_none());
    }

    #[test]
    fn test_worker_start_display_and_source_preserve_io_error() {
        let error = LocalExecutorCreateError::WorkerStart(std::io::Error::other("thread limit"));

        assert_eq!(error.to_string(), "failed to start local I/O worker: thread limit");
        assert_eq!(Error::source(&error).unwrap().to_string(), "thread limit");
    }
}
