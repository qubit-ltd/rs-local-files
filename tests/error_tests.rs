// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::error::Error;
use std::io;
use std::path::Path;

use qubit_local_files::LocalFileError;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::LocalTempSealError;
use qubit_local_files::error::LocalFileEffectState;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::error::LocalFileErrorSource;
use qubit_local_files::error::LocalFileOperation;
use qubit_local_files::error::LocalPathCodecError;
use qubit_local_files::error::LocalResourceKind;
use qubit_local_files::error::LocalResourceLimitError;
use qubit_local_files::options::LocalSealOptions;
use qubit_local_files::options::LocalTempFileOptions;

/// Verifies invalid UTF-8 Debug output omits bytes while retaining typed
/// access.
#[test]
fn test_invalid_encoding_debug_omits_body_and_preserves_source() {
    let bytes = vec![0xff, b'S', b'E', b'C', b'R', b'E', b'T'];
    let utf8 = String::from_utf8(bytes.clone()).expect_err("fixture must be invalid UTF-8");
    let expected_display = utf8.utf8_error().to_string();
    let source = LocalFileErrorSource::InvalidEncoding(utf8);
    assert_eq!(expected_display, source.to_string());
    assert!(
        Error::source(&source)
            .and_then(|cause| cause.downcast_ref::<std::string::FromUtf8Error>())
            .is_some()
    );
    for debug in [format!("{source:?}"), format!("{source:#?}")] {
        assert!(debug.contains("InvalidEncoding"));
        assert!(debug.contains("byte_len"));
        assert!(debug.contains("valid_up_to"));
        assert!(!debug.contains(&format!("{bytes:?}")));
        assert!(!debug.contains("bytes:"));
        assert!(debug.len() < 1024);
    }
    match source {
        LocalFileErrorSource::InvalidEncoding(error) => assert_eq!(error.as_bytes(), bytes),
        _ => panic!("the original typed source must remain available"),
    }
}

/// Verifies read_text Debug output remains bounded for large invalid input.
#[test]
fn test_read_text_debug_stays_bounded_for_large_invalid_input() {
    let directory = tempfile::tempdir().expect("temporary directory should be created");
    let path = directory.path().join("invalid");
    let mut bytes = vec![b'x'; 1024 * 1024];
    bytes[0] = 0xff;
    std::fs::write(&path, &bytes).expect("fixture should be written");
    let filesystem = LocalFileSystem::host().expect("host filesystem should initialize");
    let error = filesystem
        .read_text(&path)
        .expect_err("invalid bytes should be rejected");

    assert_eq!(LocalFileErrorKind::InvalidEncoding, error.kind());
    assert_eq!(LocalFileOperation::Read, error.operation());
    match error.typed_source().expect("typed source should be retained") {
        LocalFileErrorSource::InvalidEncoding(source) => assert_eq!(source.as_bytes(), bytes),
        _ => panic!("read_text should retain its UTF-8 decoding source"),
    }
    for debug in [format!("{error:?}"), format!("{error:#?}")] {
        assert!(debug.len() < 1024);
        assert!(!debug.contains("bytes:"));
    }
}

/// Verifies the standard source chain and consuming conversions retain an
/// invalid-encoding failure produced by a real text read.
#[test]
fn test_read_text_invalid_encoding_source_survives_error_conversions() {
    let directory = tempfile::tempdir().expect("temporary directory should be created");
    let path = directory.path().join("invalid");
    std::fs::write(&path, [0xff, b'x']).expect("invalid UTF-8 fixture should be written");
    let filesystem = LocalFileSystem::host().expect("host filesystem should initialize");

    let error = filesystem.read_text(&path).expect_err("invalid UTF-8 should fail");
    assert_eq!(LocalFileErrorKind::InvalidEncoding, error.kind());
    assert_eq!(LocalFileOperation::Read, error.operation());
    assert_eq!(Some(path.as_path()), error.path());
    assert!(
        error
            .source()
            .and_then(|source| source.downcast_ref::<std::string::FromUtf8Error>())
            .is_some()
    );

    let source = error.into_source().expect("typed UTF-8 source should transfer");
    match source {
        LocalFileErrorSource::InvalidEncoding(source) => {
            assert_eq!(source.as_bytes(), [0xff, b'x'])
        }
        other => panic!("expected invalid-encoding source, got {other:?}"),
    }

    let error = filesystem
        .read_text(&path)
        .expect_err("invalid UTF-8 should still fail");
    let io_error = error.into_io_error();
    assert_eq!(io::ErrorKind::InvalidData, io_error.kind());
    let structured = io_error
        .get_ref()
        .and_then(|source| source.downcast_ref::<LocalFileError>())
        .expect("I/O adapter should own the structured error");
    assert_eq!(Some(path.as_path()), structured.path());
    assert!(matches!(
        structured.typed_source(),
        Some(LocalFileErrorSource::InvalidEncoding(source)) if source.as_bytes() == [0xff, b'x']
    ));
}

/// Verifies non-encoding source variants retain tuple Debug and source links.
#[test]
fn test_other_local_file_error_sources_keep_debug_shape_and_source() {
    let io_source = LocalFileErrorSource::Io(io::Error::from(io::ErrorKind::NotFound));
    assert!(format!("{io_source:?}").starts_with("Io("));
    assert!(Error::source(&io_source).is_some());

    let codec_source = LocalFileErrorSource::PathCodec(LocalPathCodecError::InvalidEscape { offset: 3 });
    assert!(format!("{codec_source:?}").starts_with("PathCodec("));
    assert!(Error::source(&codec_source).is_some());

    let limit_source =
        LocalFileErrorSource::ResourceLimit(LocalResourceLimitError::new(LocalResourceKind::Entry, 4, 1, 2));
    assert!(format!("{limit_source:?}").starts_with("ResourceLimit("));
    assert!(Error::source(&limit_source).is_some());

    let recovery_source = LocalFileErrorSource::Recovery(Box::new(LocalFileError::new(
        LocalFileErrorKind::RequirementNotMet,
        LocalFileOperation::Commit,
    )));
    assert!(format!("{recovery_source:?}").starts_with("Recovery("));
    assert!(Error::source(&recovery_source).is_some());
}

/// Verifies that native I/O errors retain structured operation and path
/// context.
#[test]
fn test_local_file_error_from_io_preserves_context() {
    let error = LocalFileError::from_io(
        LocalFileOperation::Metadata,
        Some(Path::new("missing").to_path_buf()),
        None,
        io::Error::from(io::ErrorKind::NotFound),
    );

    assert_eq!(LocalFileErrorKind::NotFound, error.kind());
    assert_eq!(LocalFileOperation::Metadata, error.operation());
    assert_eq!(Some(Path::new("missing")), error.path());
    assert_eq!(None, error.target());
    assert_eq!(
        Some(io::ErrorKind::NotFound),
        error
            .source()
            .and_then(|source| source.downcast_ref::<io::Error>())
            .map(io::Error::kind),
    );
}

/// Verifies ordinary errors expose their stable classification as the cause
/// without claiming a namespace effect.
#[test]
fn test_local_file_error_cause_and_effect_for_ordinary_error() {
    let error = LocalFileError::from_io(
        LocalFileOperation::Metadata,
        None,
        None,
        io::Error::from(io::ErrorKind::PermissionDenied),
    );

    assert_eq!(Some(LocalFileErrorKind::PermissionDenied), error.cause_kind());
    assert_eq!(None, error.effect_state());
}

/// Verifies a resource-limit source and a later cleanup failure remain
/// distinct.
#[test]
fn test_resource_limit_and_cleanup_sources_are_preserved_independently() {
    let source = LocalResourceLimitError::new(LocalResourceKind::Entry, 4, 1, 2);
    let error = LocalFileError::from_io(
        LocalFileOperation::Copy,
        Some(Path::new("source").to_path_buf()),
        None,
        io::Error::other(source),
    )
    .with_cleanup_error(LocalFileError::from_io(
        LocalFileOperation::Cleanup,
        Some(Path::new("temporary").to_path_buf()),
        None,
        io::Error::from(io::ErrorKind::PermissionDenied),
    ));

    assert_eq!(Some(&source), error.resource_limit_error());
    assert!(error.io_error().is_none());
    let cleanup = error.cleanup_error().expect("cleanup error should be retained");
    assert_eq!(LocalFileOperation::Cleanup, cleanup.operation());
    assert_eq!(
        Some(io::ErrorKind::PermissionDenied),
        cleanup.io_error().map(io::Error::kind)
    );
    assert!(Error::source(&error).is_some());
}

/// Verifies source-free policy errors map to their compatible I/O kind.
#[test]
fn test_source_free_error_reason_maps_to_the_compatible_io_kind() {
    let error = LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::Commit)
        .with_reason("the requested guarantee is unavailable");

    assert_eq!(Some("the requested guarantee is unavailable"), error.reason());
    assert_eq!(io::ErrorKind::Unsupported, error.io_error_kind());
    assert!(error.typed_source().is_none());
    assert!(error.to_string().contains("requested guarantee"));
}

/// Verifies effect markers remain conservative when no originating source is
/// retained by the basic error.
#[test]
fn test_local_file_error_effect_markers_without_cause() {
    let partial = LocalFileError::new(
        LocalFileErrorKind::PublicationIncomplete,
        LocalFileOperation::DeleteDirectory,
    );
    assert_eq!(None, partial.cause_kind());
    assert_eq!(Some(LocalFileEffectState::PartiallyApplied), partial.effect_state());

    let indeterminate = LocalFileError::new(LocalFileErrorKind::Indeterminate, LocalFileOperation::Rename);
    assert_eq!(None, indeterminate.cause_kind());
    assert_eq!(Some(LocalFileEffectState::Indeterminate), indeterminate.effect_state());
}

/// Verifies the effect-state vocabulary is publicly constructible and
/// remains distinct from the absence of an inferred state.
#[test]
fn test_local_file_effect_state_variants_are_stable() {
    assert_ne!(LocalFileEffectState::Unchanged, LocalFileEffectState::Applied);
    assert_ne!(
        LocalFileEffectState::PartiallyApplied,
        LocalFileEffectState::Indeterminate
    );
}

/// Verifies that requirement failures do not masquerade as ordinary I/O errors.
#[test]
fn test_local_file_error_requirement_not_met_is_structured() {
    let error = LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::OpenWriter);

    assert_eq!(LocalFileErrorKind::RequirementNotMet, error.kind());
    assert_eq!(LocalFileOperation::OpenWriter, error.operation());
    assert!(error.source().is_none());
}

/// Verifies policy failures can expose a stable human-readable reason.
#[test]
fn test_local_file_error_reason_is_structured_and_displayed() {
    let error = LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::OpenWriter)
        .with_reason("required atomic publication is unavailable");

    assert_eq!(Some("required atomic publication is unavailable"), error.reason(),);
    assert!(error.to_string().contains("required atomic publication is unavailable"));
}

/// Verifies conversion to a standard I/O error preserves the native error kind.
#[test]
fn test_local_file_error_into_io_error_preserves_kind_and_context() {
    let error = LocalFileError::from_io(
        LocalFileOperation::Metadata,
        Some(Path::new("missing").to_path_buf()),
        None,
        io::Error::from(io::ErrorKind::NotFound),
    );

    let error = error.into_io_error();

    assert_eq!(io::ErrorKind::NotFound, error.kind());
    assert!(error.to_string().contains("Metadata failed"));
}

/// Verifies source-free classifications map to their nearest standard I/O
/// kinds and that typed sources can be consumed.
#[test]
fn test_local_file_error_adapts_source_free_kinds_and_consumes_source() {
    for (error_kind, io_kind) in [
        (LocalFileErrorKind::AlreadyExists, io::ErrorKind::AlreadyExists),
        (LocalFileErrorKind::InvalidPath, io::ErrorKind::InvalidInput),
        (LocalFileErrorKind::InvalidOptions, io::ErrorKind::InvalidInput),
        (LocalFileErrorKind::InvalidState, io::ErrorKind::InvalidInput),
        (LocalFileErrorKind::NotDirectory, io::ErrorKind::NotADirectory),
        (LocalFileErrorKind::IsDirectory, io::ErrorKind::IsADirectory),
        (LocalFileErrorKind::NotFound, io::ErrorKind::NotFound),
        (LocalFileErrorKind::PermissionDenied, io::ErrorKind::PermissionDenied),
        (LocalFileErrorKind::ResourceLimit, io::ErrorKind::Other),
        (LocalFileErrorKind::DataCorruption, io::ErrorKind::InvalidData),
        (LocalFileErrorKind::RequirementNotMet, io::ErrorKind::Unsupported),
        (LocalFileErrorKind::Unsupported, io::ErrorKind::Unsupported),
        (LocalFileErrorKind::TypeConflict, io::ErrorKind::Other),
        (LocalFileErrorKind::PublicationIncomplete, io::ErrorKind::Other),
        (LocalFileErrorKind::Indeterminate, io::ErrorKind::Other),
        (LocalFileErrorKind::Io, io::ErrorKind::Other),
    ] {
        assert_eq!(
            io_kind,
            LocalFileError::new(error_kind, LocalFileOperation::Metadata)
                .into_io_error()
                .kind(),
        );
    }

    let source = LocalFileError::from_io(
        LocalFileOperation::OpenReader,
        None,
        None,
        io::Error::from(io::ErrorKind::NotFound),
    );
    assert_eq!(Some(io::ErrorKind::NotFound), source.io_error().map(io::Error::kind));
    assert_eq!(io::ErrorKind::NotFound, source.io_error_kind());
    assert!(source.into_source().is_some());
}

/// Verifies optional path context and source accessors preserve their
/// source-free semantics.
#[test]
fn test_local_file_error_exposes_optional_context_without_source() {
    let error = LocalFileError::new(LocalFileErrorKind::InvalidOptions, LocalFileOperation::OpenWriter)
        .with_current_directory(Path::new("/work").to_path_buf())
        .with_path(Path::new("source").to_path_buf())
        .with_target(Path::new("target").to_path_buf());

    assert_eq!(Some(Path::new("/work")), error.current_directory());
    assert_eq!(Some(Path::new("source")), error.path());
    assert_eq!(Some(Path::new("target")), error.target());
    assert!(error.typed_source().is_none());
    assert!(Error::source(&error).is_none());
    assert!(error.into_source().is_none());
}

fn require_standard_error<E: Error + 'static>() {}

fn seal_failure_propagates_as_standard_error() -> Result<(), Box<dyn Error>> {
    let parent = tempfile::tempdir()?;
    let mut temporary = LocalFileSystem::host()?
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))?;
    temporary.close();
    let _sealed = temporary.seal_with_options(&LocalSealOptions::new())?;
    Ok(())
}

#[test]
fn test_recovery_error_seal_implements_standard_error() {
    require_standard_error::<LocalTempSealError>();
    let parent = tempfile::tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    temporary.close();
    let failure = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect_err("sealing a closed temporary file should fail");
    let source = Error::source(&failure)
        .and_then(|source| source.downcast_ref::<LocalFileError>())
        .expect("standard source should be the structured cause");
    assert!(std::ptr::eq(source, failure.cause()));
    let mut resource = failure.into_resource();
    resource
        .cleanup()
        .expect("seal error should retain a cleanable resource");
    assert!(seal_failure_propagates_as_standard_error().is_err());
}

/// Verifies PWD changes have their own stable operation classification.
#[test]
fn test_set_current_directory_operation_is_public() {
    assert_eq!(
        LocalFileOperation::SetCurrentDirectory,
        std::hint::black_box(LocalFileOperation::SetCurrentDirectory),
    );
}

/// Verifies resource-limit errors preserve the complete budget facts and source
/// chain.
#[test]
fn test_local_resource_limit_error_preserves_budget_facts() {
    let source = LocalResourceLimitError::new(LocalResourceKind::OpenDirectory, 4, 0, 1);
    assert_eq!(LocalResourceKind::OpenDirectory, source.resource());
    assert_eq!(4, source.limit());
    assert_eq!(0, source.remaining());
    assert_eq!(1, source.requested());
    assert!(source.to_string().contains("open directory"));
    assert!(std::error::Error::source(&source).is_none());

    let error = LocalFileError::new(LocalFileErrorKind::ResourceLimit, LocalFileOperation::List)
        .with_path(Path::new("root/child").to_path_buf());
    assert_eq!(LocalFileErrorKind::ResourceLimit, error.kind());
    assert!(error.resource_limit_error().is_none());
    assert_eq!(io::ErrorKind::Other, error.into_io_error().kind());
}

/// Verifies every resource kind has a stable diagnostic and that a resource
/// limit can participate in the typed local-error source chain.
#[test]
fn test_resource_limit_error_formats_all_resource_kinds_and_chains() {
    let cases = [
        (LocalResourceKind::Depth, "depth"),
        (LocalResourceKind::OpenDirectory, "open directory"),
        (LocalResourceKind::Entry, "entry"),
        (LocalResourceKind::SeenNameBytes, "seen-name bytes"),
        (LocalResourceKind::PathComponentBytes, "path-component bytes"),
        (LocalResourceKind::CopiedBytes, "copied bytes"),
    ];

    for (resource, expected_name) in cases {
        let error = LocalResourceLimitError::new(resource, 8, 2, 3);
        assert!(error.to_string().contains(expected_name));

        let source = LocalFileErrorSource::ResourceLimit(error);
        assert!(source.to_string().contains(expected_name));
        assert!(Error::source(&source).is_some());
    }
}

/// Verifies resource-limit accessors remain callable through their stable
/// public function signatures rather than only through inlined call sites.
#[test]
fn test_resource_limit_error_exposes_all_public_accessors() {
    let construct = std::hint::black_box(
        LocalResourceLimitError::new as fn(LocalResourceKind, usize, usize, usize) -> LocalResourceLimitError,
    );
    let resource =
        std::hint::black_box(LocalResourceLimitError::resource as fn(&LocalResourceLimitError) -> LocalResourceKind);
    let limit = std::hint::black_box(LocalResourceLimitError::limit as fn(&LocalResourceLimitError) -> usize);
    let remaining = std::hint::black_box(LocalResourceLimitError::remaining as fn(&LocalResourceLimitError) -> usize);
    let requested = std::hint::black_box(LocalResourceLimitError::requested as fn(&LocalResourceLimitError) -> usize);
    let error = construct(LocalResourceKind::CopiedBytes, 10, 4, 6);

    assert_eq!(LocalResourceKind::CopiedBytes, resource(&error));
    assert_eq!(10, limit(&error));
    assert_eq!(4, remaining(&error));
    assert_eq!(6, requested(&error));
}
