// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;

#[path = "write_retry_error.rs"]
mod write_retry_error;
pub(super) use write_retry_error::WriteRetryError;

/// Writes all bytes, retrying interrupted writes and checking stop between
/// attempts.
///
/// # Type Parameters
///
/// * `W` — write operation for the remaining payload.
/// * `S` — cooperative stop checkpoint.
/// * `P` — callback for each successfully written segment.
///
/// # Parameters
///
/// * `bytes` — complete payload to write.
/// * `write` — one write attempt against the remaining bytes.
/// * `stop_requested` — returns whether retries should stop.
/// * `on_written` — observes each successful write count.
pub(super) fn write_all_retrying_interrupted<W, S, P>(
    bytes: &[u8],
    mut write: W,
    mut stop_requested: S,
    mut on_written: P,
) -> Result<(), WriteRetryError>
where
    W: FnMut(&[u8]) -> io::Result<usize>,
    S: FnMut() -> bool,
    P: FnMut(usize),
{
    let mut written = 0;
    while written < bytes.len() {
        if stop_requested() {
            return Err(WriteRetryError::Stopped);
        }
        match write(&bytes[written..]) {
            Ok(0) => {
                return Err(WriteRetryError::Io(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "write returned zero",
                )));
            }
            Ok(count) if count <= bytes.len() - written => {
                written += count;
                on_written(count);
            }
            Ok(_) => {
                return Err(WriteRetryError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "write exceeded input length",
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(WriteRetryError::Io(error)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::io::Write;

    use super::WriteRetryError;
    use super::write_all_retrying_interrupted;

    struct InterruptOnce {
        bytes: Vec<u8>,
        interrupted: bool,
    }

    impl Write for InterruptOnce {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn test_retries_interrupted_writes_and_completes_payload() {
        let mut writer = InterruptOnce {
            bytes: Vec::new(),
            interrupted: false,
        };
        write_all_retrying_interrupted(b"payload", |bytes| writer.write(bytes), || false, |_| {})
            .expect("write should retry");
        assert_eq!(writer.bytes, b"payload");
    }

    #[test]
    fn test_stop_checkpoint_aborts_interrupted_write_retry() {
        let mut writer = InterruptOnce {
            bytes: Vec::new(),
            interrupted: false,
        };
        let mut checks = 0;
        let result = write_all_retrying_interrupted(
            b"payload",
            |bytes| writer.write(bytes),
            || {
                checks += 1;
                checks > 1
            },
            |_| {},
        );
        assert!(matches!(result, Err(WriteRetryError::Stopped)));
        assert!(writer.bytes.is_empty());
    }
}
