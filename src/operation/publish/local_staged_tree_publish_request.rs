// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::path::PathBuf;

use super::LocalStagedTreeFile;

/// Owned request that creates, verifies, and publishes a staged tree.
#[derive(Debug)]
pub struct LocalStagedTreePublishRequest {
    /// Parent directory opened through the facade's captured authority.
    pub parent: PathBuf,
    /// Single native entry name for the published tree.
    pub name: std::ffi::OsString,
    /// Creation policy applied to the private staging directory.
    pub stage_options: crate::options::LocalTempDirectoryOptions,
    /// Files written under the stage; paths must be direct children. Async
    /// publication always validates the generated exact manifest, including
    /// an empty one. A configured exact manifest must agree with it; a
    /// conflict between supplied manifests is `InvalidOptions`, while a
    /// mismatch with the observed tree is `RequirementNotMet`.
    pub files: Vec<LocalStagedTreeFile>,
    /// Durability, access, and validation options for publication. The
    /// generated staged manifest is always validated; an explicit exact
    /// manifest must agree with it and with the observed tree.
    pub publish_options: crate::options::LocalTreePublishOptions,
}
