use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn select_cargo_target_dir(explicit: Option<&OsStr>, fixture_target: &Path) -> PathBuf {
    explicit.map_or_else(|| fixture_target.to_path_buf(), PathBuf::from)
}

#[cfg(test)]
pub(crate) fn configure_cargo_target(
    command: &mut Command,
    explicit: Option<&OsStr>,
    fixture_target: &Path,
) {
    let target = select_cargo_target_dir(explicit, fixture_target);
    command.env("CARGO_TARGET_DIR", target);
}

#[cfg(test)]
mod tests {
    use super::{configure_cargo_target, select_cargo_target_dir};
    use std::ffi::OsStr;
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn explicit_target_is_inherited_without_replacement() {
        assert_eq!(
            select_cargo_target_dir(
                Some(OsStr::new("caller-target")),
                Path::new("fixture-target")
            ),
            Path::new("caller-target")
        );
    }

    #[test]
    fn missing_target_uses_fixture_target_and_sets_child_environment() {
        assert_eq!(
            select_cargo_target_dir(None, Path::new("fixture-target")),
            Path::new("fixture-target")
        );
        let mut command = Command::new("cargo");
        command.env_remove("CARGO_TARGET_DIR");
        configure_cargo_target(&mut command, None, Path::new("fixture-target"));
        assert_eq!(
            command
                .get_envs()
                .find(|(name, _)| *name == OsStr::new("CARGO_TARGET_DIR"))
                .and_then(|(_, value)| value),
            Some(OsStr::new("fixture-target"))
        );
    }
}
