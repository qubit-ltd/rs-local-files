// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

// Error-source behavior is covered through the public error integration tests.
use std::error::Error;
use std::fmt;
use std::io;

use super::LocalFileError;
use super::LocalPathCodecError;
use super::LocalReadLimitError;
use super::LocalResourceLimitError;

/// Typed source retained by a local filesystem operation failure.
///
/// Debug output for [`Self::InvalidEncoding`] reports byte-length and decoding
/// position metadata without printing the input body. The typed source still
/// retains the original bytes for callers that explicitly need to inspect them.
/// [`Self::ReadLimit`] retains an observed length and configured limit, while
/// allocation failures remain available through [`Self::Io`].
///
/// # Examples
///
/// ```
/// use std::io;
///
/// use qubit_local_files::error::LocalFileErrorSource;
///
/// let source = LocalFileErrorSource::Io(io::Error::from(io::ErrorKind::NotFound));
/// assert!(matches!(source, LocalFileErrorSource::Io(_)));
/// ```
#[must_use]
#[non_exhaustive]
pub enum LocalFileErrorSource {
    /// File contents failed UTF-8 decoding.
    InvalidEncoding(
        /// Retained UTF-8 decoding failure.
        std::string::FromUtf8Error,
    ),
    /// Operating-system I/O failure.
    Io(
        /// Retained operating-system error.
        io::Error,
    ),
    /// Canonical native path conversion failure.
    PathCodec(
        /// Retained canonical path conversion error.
        LocalPathCodecError,
    ),
    /// Local resource budget could not satisfy an acquisition request.
    ResourceLimit(
        /// Retained structured resource-budget error.
        LocalResourceLimitError,
    ),
    /// Observed read length exceeded its configured limit.
    ReadLimit(
        /// Retained read-limit facts.
        LocalReadLimitError,
    ),
    /// Structured failure retaining an explicit recovery resource.
    Recovery(
        /// The complete error and its owned recovery resource.
        Box<LocalFileError>,
    ),
}

/// Formats the source while keeping invalid input bytes out of diagnostic
/// output.
impl fmt::Debug for LocalFileErrorSource {
    /// Formats the retained source metadata and error details.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination for the debug representation.
    ///
    /// # Returns
    ///
    /// `Ok(())` when formatting succeeds, or the formatter's error otherwise.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEncoding(error) => formatter
                .debug_struct("InvalidEncoding")
                .field("byte_len", &error.as_bytes().len())
                .field("utf8_error", &error.utf8_error())
                .finish(),
            Self::Io(error) => formatter.debug_tuple("Io").field(error).finish(),
            Self::PathCodec(error) => formatter.debug_tuple("PathCodec").field(error).finish(),
            Self::ResourceLimit(error) => formatter.debug_tuple("ResourceLimit").field(error).finish(),
            Self::ReadLimit(error) => formatter.debug_tuple("ReadLimit").field(error).finish(),
            Self::Recovery(error) => formatter.debug_tuple("Recovery").field(error).finish(),
        }
    }
}

impl fmt::Display for LocalFileErrorSource {
    /// Formats the retained typed failure source.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination for the source's display representation.
    ///
    /// # Returns
    ///
    /// `Ok(())` when formatting succeeds, or the formatter's error otherwise.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEncoding(error) => error.fmt(formatter),
            Self::Io(error) => error.fmt(formatter),
            Self::PathCodec(error) => error.fmt(formatter),
            Self::ResourceLimit(error) => error.fmt(formatter),
            Self::ReadLimit(error) => error.fmt(formatter),
            Self::Recovery(error) => error.fmt(formatter),
        }
    }
}

impl Error for LocalFileErrorSource {
    /// Returns the concrete I/O, codec, or resource-limit error retained here.
    ///
    /// # Parameters
    ///
    /// - `self`: Source whose underlying error is exposed.
    ///
    /// # Returns
    ///
    /// The retained underlying error, or `None` when the source does not expose
    /// a nested error.
    #[inline]
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidEncoding(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::PathCodec(error) => Some(error),
            Self::ResourceLimit(error) => Some(error),
            Self::ReadLimit(error) => Some(error),
            Self::Recovery(error) => Some(error.as_ref()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LocalFileErrorSource;

    #[test]
    fn test_invalid_encoding_debug_redacts_input_bytes() {
        let secret = b"private payload\xff";
        let error = String::from_utf8(secret.to_vec()).expect_err("payload must be invalid UTF-8");
        let source = LocalFileErrorSource::InvalidEncoding(error);

        let debug = format!("{source:?}");
        assert!(debug.contains("InvalidEncoding"));
        assert!(debug.contains("byte_len"));
        assert!(!debug.contains("private payload"));
    }
}
