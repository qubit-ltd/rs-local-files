// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::time::Duration;

use crate::LocalSymlinkPolicy;
use crate::options::LocalReadOptions;
use crate::options::LocalSnapshotOptions;

#[test]
fn test_snapshot_options_builder_preserves_configuration() {
    let read_options = LocalReadOptions::new().with_open_retry_timeout(Duration::from_secs(3));
    let options = LocalSnapshotOptions::builder(17)
        .read_options(read_options)
        .symlink_policy(LocalSymlinkPolicy::Reject)
        .build();

    assert_eq!(17, options.max_bytes());
    assert_eq!(&read_options, options.read_options());
    assert_eq!(Some(LocalSymlinkPolicy::Reject), options.symlink_policy());
}
