use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

const USAGE: &str = "Usage: cargo xtask build [--target <linux|windows|all>]\n\
                    Build releases from Linux and copy artifacts to dist/linux/ and dist/windows/.\n\
                    Targets may also be passed positionally. The default is linux.";
const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";

enum Platform {
    Linux,
    Windows,
}

struct Artifact {
    source: PathBuf,
    relative: PathBuf,
}

impl Artifact {
    fn new(source: PathBuf, relative: impl Into<PathBuf>) -> Self {
        Self {
            source,
            relative: relative.into(),
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let command = args.next();
    let option = args.next();
    let value = args.next();
    let target_name = match (
        command.as_deref(),
        option.as_deref(),
        value.as_deref(),
        args.next(),
    ) {
        (None | Some("-h" | "--help"), None, None, None)
        | (Some("build"), Some("-h" | "--help"), None, None) => {
            println!("{USAGE}");
            return Ok(());
        }
        (Some("build"), None, None, None) => "linux",
        (Some("build"), Some("--target"), None, None) => {
            return Err(format!("--target requires a value\n{USAGE}").into());
        }
        (Some("build"), Some(target_name), None, None)
        | (Some("build"), Some("--target"), Some(target_name), None) => target_name,
        _ => return Err(USAGE.into()),
    };
    let platforms: &[Platform] = match target_name {
        "linux" => &[Platform::Linux],
        "windows" => &[Platform::Windows],
        "all" => &[Platform::Linux, Platform::Windows],
        _ => return Err(format!("unknown target '{target_name}'\n{USAGE}").into()),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is inside the workspace root");
    let target = cargo_target_directory(root)?;
    let dist = root.join("dist");
    let mut releases = Vec::new();
    for platform in platforms {
        let (script, subdirectory, artifacts) = match platform {
            Platform::Linux => {
                let archive = format!("xsftp-linux-{}.tar.gz", linux_host(root)?);
                (
                    "build-linux.sh",
                    "linux",
                    vec![
                        Artifact::new(target.join("release/xsftp"), "xsftp"),
                        Artifact::new(target.join(&archive), archive),
                        Artifact::new(root.join("packaging/linux/install.sh"), "install.sh"),
                        Artifact::new(
                            root.join("packaging/linux/dev.xsftp.desktop"),
                            "share/applications/dev.xsftp.desktop",
                        ),
                        Artifact::new(
                            root.join("crates/xsftp-app/assets/icon.png"),
                            "share/icons/hicolor/256x256/apps/dev.xsftp.png",
                        ),
                        Artifact::new(
                            root.join("LICENSES/syntax-highlighting.txt"),
                            "LICENSES/syntax-highlighting.txt",
                        ),
                    ],
                )
            }
            Platform::Windows => (
                "build-win.sh",
                "windows",
                vec![Artifact::new(
                    target.join(WINDOWS_TARGET).join("release/xsftp.exe"),
                    "xsftp.exe",
                )],
            ),
        };

        let status = Command::new("bash")
            .arg(script)
            .current_dir(root)
            .status()?;
        if !status.success() {
            return Err(format!("{script} failed with {status}").into());
        }
        releases.push((dist.join(subdirectory), artifacts));
    }
    publish(&releases)
}

fn cargo_target_directory(root: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1", "--locked"])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    metadata["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata did not report the target directory".into())
}

fn linux_host(root: &Path) -> Result<String, Box<dyn Error>> {
    let output = Command::new("rustc")
        .arg("-vV")
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(format!("rustc -vV failed with {}", output.status).into());
    }
    String::from_utf8(output.stdout)?
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::to_owned)
        .ok_or_else(|| "rustc did not report the host triple".into())
}

fn publish(releases: &[(PathBuf, Vec<Artifact>)]) -> Result<(), Box<dyn Error>> {
    let mut staged = Vec::new();
    for (directory, artifacts) in releases {
        fs::create_dir_all(directory)?;
        for artifact in artifacts {
            let destination = directory.join(&artifact.relative);
            let parent = destination
                .parent()
                .expect("artifact has a parent directory");
            fs::create_dir_all(parent)?;
            let temporary = tempfile::NamedTempFile::new_in(parent)?;
            fs::copy(&artifact.source, temporary.path()).map_err(|error| {
                format!("could not copy {}: {error}", artifact.source.display())
            })?;
            staged.push((temporary, destination));
        }
    }
    for (temporary, destination) in staged {
        temporary.persist(&destination)?;
        println!("{}", destination.display());
    }
    Ok(())
}
