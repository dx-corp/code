//! Which native executable belongs to an npm install of Deixic Code.

use std::path::Path;

const NATIVE_EXECUTABLE_NAME: &str = if cfg!(windows) {
    "maestro.exe"
} else {
    "maestro"
};

/// The native binary ships in `vendor/maestro/<platform>/` of the package, or
/// in its `deixic-code-<os>-<arch>` optional dependency from the same scope: nested in the
/// package's own `node_modules`, or beside it in the same scope (hoisted npm,
/// pnpm and bun layouts). Both paths are canonical.
pub(super) fn package_owns_executable(package_root: &Path, executable: &Path) -> bool {
    if executable.file_name() != Some(std::ffi::OsStr::new(NATIVE_EXECUTABLE_NAME)) {
        return false;
    }
    if let Ok(relative) = executable.strip_prefix(package_root) {
        let components = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>();
        if components.len() == 4 && components[0] == "vendor" && components[1] == "maestro" {
            return true;
        }
    }
    let Some(platform_package) = executable.parent() else {
        return false;
    };
    let Some(directory) = platform_package.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let is_platform_package = directory
        .strip_prefix("deixic-code-")
        .is_some_and(|platform| {
            matches!(
                platform,
                "darwin-arm64" | "darwin-x64" | "linux-arm64" | "linux-x64"
            )
        });
    if !is_platform_package {
        return false;
    }
    // The platform package lives in the main package's own npm scope.
    let Some(scope) = package_root.parent() else {
        return false;
    };
    let Some(scope_name) = scope.file_name() else {
        return false;
    };
    [
        package_root
            .join("node_modules")
            .join(scope_name)
            .join(directory),
        scope.join(directory),
    ]
    .into_iter()
    .filter_map(|candidate| dunce::canonicalize(candidate).ok())
    .any(|candidate| candidate == platform_package)
}

#[cfg(test)]
mod tests {
    use super::package_owns_executable;
    use std::fs;

    #[test]
    fn platform_optional_dependency_belongs_to_the_install() {
        let temporary = tempfile::tempdir().expect("temp directory");
        let scope = temporary.path().join("lib/node_modules/@evalops");
        let package_root = scope.join("deixic-code");
        let vendor = package_root.join("vendor/maestro/linux-x64/maestro");
        let hoisted = scope.join("deixic-code-linux-x64/maestro");
        let nested = package_root.join("node_modules/@evalops/deixic-code-darwin-arm64/maestro");
        let unrelated = scope.join("other-tool/maestro");
        let unsupported = scope.join("deixic-code-windows-x64/maestro");
        let elsewhere = temporary.path().join("elsewhere/@evalops/deixic-code");
        fs::create_dir_all(&elsewhere).expect("other root");
        for executable in [&vendor, &hoisted, &nested, &unrelated, &unsupported] {
            fs::create_dir_all(executable.parent().expect("parent")).expect("create dir");
            fs::write(executable, b"binary").expect("write binary");
        }
        let canonical = |path: &std::path::Path| dunce::canonicalize(path).expect("canonical");
        let root = canonical(&package_root);
        for executable in [&vendor, &hoisted, &nested] {
            assert!(
                package_owns_executable(&root, &canonical(executable)),
                "{executable:?} belongs to the install"
            );
        }
        // A binary outside the package and its platform dependency never turns
        // an arbitrary directory into an update target.
        for executable in [&unrelated, &unsupported] {
            assert!(!package_owns_executable(&root, &canonical(executable)));
        }
        assert!(!package_owns_executable(
            &canonical(&elsewhere),
            &canonical(&hoisted)
        ));
    }
}
