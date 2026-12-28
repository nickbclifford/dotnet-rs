//! # dotnet-build-tools
//!
//! Shared helpers for deterministic build-script input scanning and caching.
//! Used by `dotnet-cli/build.rs` and `dotnet-assemblies/build.rs` to avoid
//! re-running MSBuild/dotnet restore when fixture inputs have not changed.
//!
//! ## Key Functions
//!
//! - [`cargo_profile_target_dir_from_out_dir`]: derives the Cargo target-profile
//!   directory from `OUT_DIR`.
//! - Fixture hash and input discovery utilities used by fixture caching tools.

use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    io,
    path::{Path, PathBuf},
    process::Command,
};

pub mod support_slots;

const SHARED_MSBUILD_INPUT_FILE_NAMES: &[&str] = &[
    "Directory.Build.props",
    "Directory.Build.targets",
    "Directory.Packages.props",
    "global.json",
    "nuget.config",
    "NuGet.config",
];

/// Returns `<target>/<profile>` from Cargo `OUT_DIR`.
///
/// Typical `OUT_DIR` shape:
/// `<target>/<profile>/build/<pkg>-<hash>/out`.
pub fn cargo_profile_target_dir_from_out_dir(out_dir: &Path) -> PathBuf {
    for ancestor in out_dir.ancestors() {
        if ancestor.file_name().is_some_and(|name| name == "build")
            && let Some(profile_dir) = ancestor.parent()
        {
            return profile_dir.to_path_buf();
        }
    }

    // Fallback for unexpected layouts: keep outputs under OUT_DIR.
    out_dir.to_path_buf()
}

/// Recursively collects files with the provided extension (without dot).
/// Entries are traversed in sorted order for deterministic outputs.
pub fn collect_files_with_extension(root: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_files_with_extension_inner(root, extension, &mut files)?;
    Ok(files)
}

fn collect_files_with_extension_inner(
    root: &Path,
    extension: &str,
    out: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(root)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_files_with_extension_inner(&path, extension, out)?;
        } else if path.extension().and_then(|part| part.to_str()) == Some(extension) {
            out.push(path);
        }
    }

    Ok(())
}

/// Hashes `path` and file bytes when present. Missing files are treated as absent input.
pub fn hash_if_present<H: Hasher>(hasher: &mut H, path: &Path) -> io::Result<bool> {
    match fs::read(path) {
        Ok(content) => {
            path.to_string_lossy().hash(hasher);
            content.hash(hasher);
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn hash_value_u64<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Returns true when Cargo is invoking rustc through clippy-driver wrappers.
pub fn is_clippy_invocation() -> bool {
    fn env_is_clippy_driver(var: &str) -> bool {
        std::env::var_os(var).is_some_and(|value| {
            Path::new(&value)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.to_ascii_lowercase().starts_with("clippy-driver"))
        })
    }

    env_is_clippy_driver("RUSTC_WORKSPACE_WRAPPER")
        || env_is_clippy_driver("RUSTC_WRAPPER")
        || std::env::var_os("CLIPPY_ARGS").is_some()
}

/// Returns true when dotnet build work should be skipped for build scripts.
pub fn should_skip_dotnet_build() -> bool {
    is_clippy_invocation() || std::env::var("DOTNET_SKIP_BUILD").is_ok_and(|v| v == "1")
}

pub fn find_repo_root(start: &Path) -> PathBuf {
    for ancestor in start.ancestors() {
        if ancestor.join(".git").exists() {
            return ancestor.to_path_buf();
        }
    }
    start.to_path_buf()
}

/// Lists shared MSBuild/NuGet config files from `start_dir` up to `repo_root`.
/// Missing files are intentionally included in the returned list so callers can
/// still emit rerun directives and pick up newly introduced files.
pub fn shared_msbuild_input_candidates(start_dir: &Path, repo_root: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    for ancestor in start_dir.ancestors() {
        if !ancestor.starts_with(repo_root) {
            continue;
        }

        for file_name in SHARED_MSBUILD_INPUT_FILE_NAMES {
            candidates.push(ancestor.join(file_name));
        }

        if ancestor == repo_root {
            break;
        }
    }

    candidates
}

/// Computes fixture output directory as:
/// `<target-dir>/<target?>/<profile>/dotnet-fixtures`.
pub fn fixture_output_base(target_dir: &Path, profile: &str, target: Option<&str>) -> PathBuf {
    let mut output = target_dir.to_path_buf();
    if let Some(target_triple) = target {
        output.push(target_triple);
    }
    output.push(profile);
    output.push("dotnet-fixtures");
    output
}

/// Computes fixture cache hash from csproj + fixture + shared MSBuild inputs.
pub fn fixture_cache_hash(
    fixtures: &[PathBuf],
    tests_dir: &Path,
    shared_msbuild_inputs: &[PathBuf],
) -> io::Result<u64> {
    let mut hasher = DefaultHasher::new();

    for csproj in ["SingleFile.csproj", "BatchFixtures.csproj"] {
        let path = tests_dir.join(csproj);
        hash_if_present(&mut hasher, &path)?;
    }

    for fixture in fixtures {
        hash_if_present(&mut hasher, fixture)?;
    }

    for input in shared_msbuild_inputs {
        hash_if_present(&mut hasher, input)?;
    }

    Ok(hasher.finish())
}

/// A fixture lane besides the default one: sources under `tests/<source_dir>`, compiled one
/// assembly per file by `tests/<project>` into `<fixture output base>/<output_dir>`.
#[derive(Debug, Clone, Copy)]
pub struct FixtureLane {
    pub source_dir: &'static str,
    pub project: &'static str,
    pub output_dir: &'static str,
    /// `project`'s target framework. `BatchFixtures.csproj` reads the assets file restored for
    /// `project`, so it is built for the same framework.
    pub target_framework: &'static str,
    /// The oldest SDK major version that can build `project`.
    pub sdk_major: u32,
}

/// Fixtures built for net11.0 with `runtime-async=on` (see `SingleFileNet11.csproj`). They need
/// a .NET 11 SDK to build and the 11.x shared framework to run.
pub const NET11_FIXTURE_LANE: FixtureLane = FixtureLane {
    source_dir: "fixtures_net11",
    project: "SingleFileNet11.csproj",
    output_dir: "net11",
    target_framework: "net11.0",
    sdk_major: 11,
};

/// What a lane's output directory holds, relative to the current inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneBuildState {
    /// The lane has never been built there.
    Absent,
    /// It was built from different inputs.
    Stale,
    /// It was built from the current inputs.
    Current,
}

impl FixtureLane {
    /// The lane's fixture sources, sorted by path.
    pub fn fixtures(&self, tests_dir: &Path) -> io::Result<Vec<PathBuf>> {
        let mut fixtures = collect_files_with_extension(&tests_dir.join(self.source_dir), "cs")?;
        fixtures.sort_by_key(|path| path.to_string_lossy().to_string());
        Ok(fixtures)
    }

    /// The assembly a fixture source compiles to.
    pub fn dll_path(&self, tests_dir: &Path, output_base: &Path, fixture: &Path) -> PathBuf {
        let relative = fixture
            .strip_prefix(tests_dir.join(self.source_dir))
            .expect("fixture is under the lane's source directory");
        output_base
            .join(self.output_dir)
            .join(relative.with_extension(""))
            .join("SingleFile.dll")
    }

    /// Hash of everything the lane's build reads.
    pub fn cache_hash(
        &self,
        fixtures: &[PathBuf],
        tests_dir: &Path,
        shared_msbuild_inputs: &[PathBuf],
    ) -> io::Result<u64> {
        let mut hasher = DefaultHasher::new();
        for csproj in [self.project, "BatchFixtures.csproj"] {
            hash_if_present(&mut hasher, &tests_dir.join(csproj))?;
        }
        for path in fixtures.iter().chain(shared_msbuild_inputs) {
            hash_if_present(&mut hasher, path)?;
        }
        Ok(hasher.finish())
    }

    fn hash_file(&self, output_base: &Path) -> PathBuf {
        output_base.join(self.output_dir).join(".fixtures_hash")
    }

    /// Compares the hash recorded by the last successful [`Self::build`] into `output_base`
    /// with `hash`.
    pub fn build_state(&self, output_base: &Path, hash: u64) -> LaneBuildState {
        match fs::read_to_string(self.hash_file(output_base)) {
            Err(_) => LaneBuildState::Absent,
            Ok(recorded) if recorded.trim().parse::<u64>().ok() == Some(hash) => {
                LaneBuildState::Current
            }
            Ok(_) => LaneBuildState::Stale,
        }
    }

    /// Restores `project` and compiles every fixture of the lane, then records `hash`.
    pub fn build(&self, tests_dir: &Path, output_base: &Path, hash: u64) -> Result<(), String> {
        let lane_output = output_base.join(self.output_dir);
        fs::create_dir_all(&lane_output)
            .map_err(|error| format!("failed to create {}: {error}", lane_output.display()))?;
        // The lane keeps its own restore output: two projects restored into one directory
        // overwrite each other's project.assets.json.
        let msbuild_dirs = [
            format!(
                "-p:BaseIntermediateOutputPath={}/",
                lane_output.join("msbuild-obj").display()
            ),
            format!(
                "-p:BaseOutputPath={}/",
                lane_output.join("msbuild-bin").display()
            ),
        ];
        let run = |args: &[&str], extra: &[String]| -> Result<(), String> {
            let status = Command::new("dotnet")
                .args(args)
                .args(extra)
                .args(&msbuild_dirs)
                .current_dir(tests_dir)
                .status()
                .map_err(|error| format!("failed to run dotnet {}: {error}", args[0]))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "dotnet {} failed for the {} fixtures with {status}",
                    args[0], self.source_dir
                ))
            }
        };
        run(&["restore", self.project, "-v:q", "--nologo"], &[])?;
        run(
            &[
                "build",
                "BatchFixtures.csproj",
                "-m",
                "-v:q",
                "--nologo",
                "-clp:ErrorsOnly",
                "--no-restore",
            ],
            &[
                format!("-p:FixtureSourceDir={}", self.source_dir),
                format!("-p:SingleFileProject={}", self.project),
                format!("-p:FixtureTargetFramework={}", self.target_framework),
                format!("-p:FixtureOutputBase={}/", lane_output.display()),
            ],
        )?;
        fs::write(self.hash_file(output_base), hash.to_string())
            .map_err(|error| format!("failed to record the fixture hash: {error}"))
    }
}

/// Whether `dotnet --list-sdks` reports an SDK whose major version is at least `major`.
pub fn dotnet_sdk_at_least(major: u32) -> bool {
    Command::new("dotnet")
        .arg("--list-sdks")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .is_some_and(|output| {
            sdk_majors(&String::from_utf8_lossy(&output.stdout)).any(|found| found >= major)
        })
}

/// Major versions in `dotnet --list-sdks` output, one `<version> [<path>]` line per SDK.
fn sdk_majors(list_sdks_output: &str) -> impl Iterator<Item = u32> + '_ {
    list_sdks_output
        .lines()
        .filter_map(|line| line.split('.').next()?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::{
        NET11_FIXTURE_LANE, cargo_profile_target_dir_from_out_dir, fixture_output_base, sdk_majors,
        shared_msbuild_input_candidates,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn reads_sdk_majors_from_list_sdks_output() {
        let output =
            "10.0.103 [/usr/share/dotnet/sdk]\n11.0.101 [/usr/share/dotnet/sdk]\n\nnot a version\n";
        assert_eq!(sdk_majors(output).collect::<Vec<_>>(), [10, 11]);
    }

    #[test]
    fn lane_dll_path_mirrors_the_source_layout() {
        let tests_dir = Path::new("/repo/crates/dotnet-cli/tests");
        assert_eq!(
            NET11_FIXTURE_LANE.dll_path(
                tests_dir,
                Path::new("/repo/target/debug/dotnet-fixtures"),
                &tests_dir.join("fixtures_net11/async/sync_completion_42.cs"),
            ),
            PathBuf::from(
                "/repo/target/debug/dotnet-fixtures/net11/async/sync_completion_42/SingleFile.dll"
            )
        );
    }

    #[test]
    fn derives_profile_dir_for_default_target_layout() {
        assert_eq!(
            cargo_profile_target_dir_from_out_dir(Path::new(
                "target/debug/build/dotnet-cli-abc123/out"
            )),
            PathBuf::from("target/debug")
        );
    }

    #[test]
    fn derives_profile_dir_for_custom_target_dir_layout() {
        assert_eq!(
            cargo_profile_target_dir_from_out_dir(Path::new(
                "/tmp/dnr-targetdir/debug/build/dotnet-cli-abc123/out"
            )),
            PathBuf::from("/tmp/dnr-targetdir/debug")
        );
    }

    #[test]
    fn derives_profile_dir_for_non_default_profile_layout() {
        assert_eq!(
            cargo_profile_target_dir_from_out_dir(Path::new(
                "target/bench-fat/build/dotnet-cli-abc123/out"
            )),
            PathBuf::from("target/bench-fat")
        );
    }

    #[test]
    fn derives_profile_dir_for_explicit_target_layout() {
        assert_eq!(
            cargo_profile_target_dir_from_out_dir(Path::new(
                "target/x86_64-unknown-linux-gnu/debug/build/dotnet-cli-abc123/out"
            )),
            PathBuf::from("target/x86_64-unknown-linux-gnu/debug")
        );
    }

    #[test]
    fn falls_back_to_out_dir_when_build_ancestor_is_missing() {
        let out_dir = Path::new("target/debug/dotnet-cli-abc123/out");
        assert_eq!(cargo_profile_target_dir_from_out_dir(out_dir), out_dir);
    }

    #[test]
    fn fixture_output_base_default_layout() {
        assert_eq!(
            fixture_output_base(Path::new("target"), "debug", None),
            PathBuf::from("target/debug/dotnet-fixtures")
        );
    }

    #[test]
    fn fixture_output_base_with_target_dir_profile_and_triple() {
        assert_eq!(
            fixture_output_base(
                Path::new("/tmp/custom-target"),
                "bench-fat",
                Some("x86_64-unknown-linux-gnu")
            ),
            PathBuf::from("/tmp/custom-target/x86_64-unknown-linux-gnu/bench-fat/dotnet-fixtures")
        );
    }

    #[test]
    fn shared_msbuild_inputs_walk_up_to_repo_root() {
        let repo_root = Path::new("/repo");
        let start_dir = Path::new("/repo/crates/dotnet-cli/tests");
        let candidates = shared_msbuild_input_candidates(start_dir, repo_root);

        assert!(candidates.contains(&PathBuf::from(
            "/repo/crates/dotnet-cli/tests/Directory.Build.props"
        )));
        assert!(candidates.contains(&PathBuf::from(
            "/repo/crates/dotnet-cli/Directory.Build.props"
        )));
        assert!(candidates.contains(&PathBuf::from("/repo/crates/Directory.Build.props")));
        assert!(candidates.contains(&PathBuf::from("/repo/Directory.Build.props")));
        assert!(candidates.contains(&PathBuf::from("/repo/NuGet.config")));
    }
}
