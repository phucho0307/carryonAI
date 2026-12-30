//! Tools that a project needs, such as Node.js. They are kept in a folder of
//! their own, so that nothing else on the computer changes.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::download::{failed, save};
use crate::fsutil::{create_private_dir, remove_all};
use crate::runtime::{find_program, version_of};
use crate::setup::Host;
use crate::{Error, Result};

/// Something to download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tool", rename_all = "kebab-case")]
pub enum Tool {
    Node {
        version: String,
    },
    /// Installs Python itself, and packages for it.
    Uv,
    /// A package manager for Node.js or Python.
    Manager {
        name: String,
        /// The newest one if it is not known.
        version: Option<String>,
    },
}

/// Written when a tool is complete.
const COMPLETE: &str = ".complete";

const UV_VERSION: &str = "0.14.0";

/// System, processor, folder on the server, file name, and checksum.
#[rustfmt::skip]
const UV_FILES: &[(&str, &str, &str, &str, &str)] = &[
    ("linux", "x86_64", "82/2e/71128f4d8235d7d82560f0c9ab305f26880a2122e4402f464dff7aae14f1",
     "manylinux2014_x86_64.manylinux_2_17_x86_64",
     "db600d1278ae358b79cad74f956e1e147a9d234303dbf67c2749bb9f0446bb66"),
    ("linux", "aarch64", "c3/9c/539451da25a0501c0512317f41678d73a97601e29693ea0737a4b3967c24",
     "manylinux2014_aarch64.manylinux_2_17_aarch64.musllinux_1_1_aarch64",
     "8e0f49f43a6b8dffa1101e53543e751f8ef2b89e2554b820dfd556bc4a4ae3c3"),
    ("macos", "x86_64", "cc/44/25800c67dc2bfc113b878c51d46efb9de2db785315106197530caa393fdf",
     "macosx_10_12_x86_64",
     "278b26679b8213678e50c675d44fe374086ae4451c10503021fba1745af1317f"),
    ("macos", "aarch64", "4f/b6/53273f03693939d28b735d44d37dadd578187efefab8f91e1b3fdfb5dbfe",
     "macosx_11_0_arm64",
     "facb765f1064d5831935155ff350e181a691aeb57671edac3df03e4fc19c43ee"),
    ("windows", "x86_64", "bf/58/06a44d31faa6c149eb8ff52b5f8788a1a7ab49a99600d648c49c96d0f53d",
     "win_amd64",
     "bf2aa77b0798ddc74520593c4a89f37deca603761eec08a792587a934f42ecb3"),
    ("windows", "aarch64", "e6/65/a1ecdbc0a69e69aaa5774e78c91db1574936e6a0c28de130b3e23f28ca23",
     "win_arm64",
     "f16a8c333b11056609b5827f2ea7fe863fd73b6110cc8626bcb4ff1e848f34c5"),
];

fn is_python_manager(name: &str) -> bool {
    matches!(name, "poetry" | "pdm" | "pipenv")
}

impl Tool {
    /// Such as `node-22.24.0`.
    fn folder(&self) -> String {
        match self {
            Self::Node { version } => format!("node-{version}"),
            Self::Uv => format!("uv-{UV_VERSION}"),
            Self::Manager { name, version } => {
                format!("{name}-{}", version.as_deref().unwrap_or("latest"))
            }
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Node { .. } => "Node.js",
            Self::Uv => "uv",
            Self::Manager { name, .. } => name,
        }
    }

    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Node { version } => Some(version),
            Self::Uv => Some(UV_VERSION),
            Self::Manager { version, .. } => version.as_deref(),
        }
    }

    /// The server that it comes from.
    pub fn server(&self) -> &'static str {
        match self {
            Self::Node { .. } => "nodejs.org",
            Self::Manager { name, .. } if !is_python_manager(name) => "npmjs.com",
            Self::Uv | Self::Manager { .. } => "pypi.org",
        }
    }

    pub(crate) fn needs_uv(&self) -> bool {
        matches!(self, Self::Manager { name, .. } if is_python_manager(name))
    }

    pub(crate) fn is_installed(&self, tools: &Path) -> bool {
        tools.join(self.folder()).join(COMPLETE).is_file()
    }

    /// The folder with its programs.
    pub(crate) fn programs(&self, tools: &Path) -> PathBuf {
        let folder = tools.join(self.folder());
        match self {
            Self::Node { .. } if !cfg!(windows) => folder.join("bin"),
            Self::Manager { name, .. } if is_python_manager(name) => folder.join("bin"),
            Self::Manager { .. } => folder.join("node_modules").join(".bin"),
            Self::Node { .. } | Self::Uv => folder,
        }
    }

    /// Downloads it. `path` is where the programs of other tools are.
    pub(crate) fn install(&self, tools: &Path, path: &OsString, host: &mut dyn Host) -> Result<()> {
        create_private_dir(tools)?;
        let place = tools.join(self.folder());
        // Left over from a time when it did not work.
        remove_all(&place)?;
        let result = match self {
            Self::Node { version } => install_node(version, tools, &place, host),
            Self::Uv => install_uv(tools, &place, host),
            Self::Manager { name, version } => {
                install_manager(name, version.as_deref(), &place, tools, path, host)
            }
        };
        let complete = place.join(COMPLETE);
        let result =
            result.and_then(|()| fs::write(&complete, "").map_err(Error::io("write", &complete)));
        if result.is_err() {
            let _ = remove_all(&place);
        }
        result
    }
}

/// The name of the official file for this computer, without its ending.
fn node_name(version: &str) -> Option<String> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "win",
        _ => return None,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "arm" => "armv7l",
        "powerpc64" => "ppc64le",
        "s390x" => "s390x",
        _ => return None,
    };
    Some(format!("node-v{version}-{os}-{arch}"))
}

fn install_node(version: &str, tools: &Path, place: &Path, host: &mut dyn Host) -> Result<()> {
    let base = format!("https://nodejs.org/dist/v{version}");
    let name =
        node_name(version).ok_or_else(|| failed(&base, "there is none for this computer"))?;
    let file = format!("{name}.{}", if cfg!(windows) { "zip" } else { "tar.gz" });
    let list = format!("{base}/SHASUMS256.txt");
    let mut sums = String::new();
    host.download(&list)?
        .take(1 << 20)
        .read_to_string(&mut sums)
        .map_err(|_| failed(&list, "the connection was lost"))?;
    let url = format!("{base}/{file}");
    let sum = sums.lines().find_map(|line| {
        let (sum, name) = line.split_once(char::is_whitespace)?;
        (name.trim() == file).then_some(sum)
    });
    let sum = sum.ok_or_else(|| failed(&url, "there is none for this computer"))?;
    let archive = save(host.download(&url)?, &url, sum, tools)?;

    let work = tempfile::Builder::new()
        .prefix(".new-")
        .tempdir_in(tools)
        .map_err(Error::io("create a folder in", tools))?;
    let broken = |e: io::Error| Error::io("take apart", place)(e);
    let input = archive.reopen().map_err(broken)?;
    if cfg!(windows) {
        let unzip = || zip::ZipArchive::new(input)?.extract(work.path());
        unzip().map_err(|e| broken(e.into()))?;
    } else {
        let input = flate2::read::GzDecoder::new(io::BufReader::new(input));
        tar::Archive::new(input)
            .unpack(work.path())
            .map_err(broken)?;
    }
    fs::rename(work.path().join(&name), place).map_err(Error::io("create", place))?;

    let tool = Tool::Node {
        version: version.to_owned(),
    };
    let program = tool.programs(tools).join(program_file("node"));
    if version_of(Command::new(program)).as_deref() == Some(version) {
        Ok(())
    } else {
        Err(failed(&url, "it does not work on this computer"))
    }
}

fn program_file(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn install_uv(tools: &Path, place: &Path, host: &mut dyn Host) -> Result<()> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let file = UV_FILES.iter().find(|f| f.0 == os && f.1 == arch);
    let (_, _, folder, name, sum) = file.ok_or_else(|| {
        failed(
            "https://pypi.org/project/uv",
            "there is none for this computer",
        )
    })?;
    let url = format!(
        "https://files.pythonhosted.org/packages/{folder}/uv-{UV_VERSION}-py3-none-{name}.whl"
    );
    let archive = save(host.download(&url)?, &url, sum, tools)?;
    create_private_dir(place)?;
    let broken = |e: io::Error| Error::io("take apart", place)(e);
    let mut archive =
        zip::ZipArchive::new(archive.reopen().map_err(broken)?).map_err(|e| broken(e.into()))?;
    for name in ["uv", "uvx"] {
        let name = program_file(name);
        let inside = format!("uv-{UV_VERSION}.data/scripts/{name}");
        let mut input = archive.by_name(&inside).map_err(|e| broken(e.into()))?;
        let mut output = File::create(place.join(name)).map_err(broken)?;
        io::copy(&mut input, &mut output).map_err(broken)?;
        make_executable(&output).map_err(broken)?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_executable(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same as on Unix")]
fn make_executable(_: &File) -> io::Result<()> {
    Ok(())
}

fn install_manager(
    name: &str,
    version: Option<&str>,
    place: &Path,
    tools: &Path,
    path: &OsString,
    host: &mut dyn Host,
) -> Result<()> {
    let program = if is_python_manager(name) { "uv" } else { "npm" };
    let file = find_program(program, path).ok_or_else(|| Error::ProgramMissing(program.into()))?;
    create_private_dir(place)?;
    let mut command = Command::new(file);
    if is_python_manager(name) {
        let package = version.map_or_else(|| name.to_owned(), |v| format!("{name}=={v}"));
        command
            .args(["tool", "install", "--no-config", &package])
            .env("UV_TOOL_DIR", place.join("tools"))
            .env("UV_TOOL_BIN_DIR", place.join("bin"));
    } else {
        let is_new_yarn = name == "yarn" && version.is_some_and(|v| !v.starts_with("1."));
        // The newer versions have another name there.
        let package = if is_new_yarn {
            "@yarnpkg/cli-dist"
        } else {
            name
        };
        let version = version.unwrap_or("latest");
        let options = ["--no-audit", "--no-fund", "--no-package-lock"];
        command
            .args(["install", "--prefix"])
            .arg(place)
            .args(options);
        if name != "bun" {
            // Only this one needs its script, which gets the real program.
            command.arg("--ignore-scripts");
        }
        command.arg(format!("{package}@{version}"));
    }
    // Not in the project, so that its settings do not count.
    prepare(command.current_dir(place), tools, path);
    if host.run(&mut command).map_err(Error::io("run", program))? {
        Ok(())
    } else {
        Err(Error::ProgramFailed(format!("{program} (for {name})")))
    }
}

/// Settings for every program that is run for the project.
pub(crate) fn prepare<'a>(
    command: &'a mut Command,
    tools: &Path,
    path: &OsString,
) -> &'a mut Command {
    // These belong to whatever the user has open right now.
    for name in [
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "PYTHONHOME",
        "PYTHONPATH",
        "UV_PYTHON",
        "UV_PROJECT_ENVIRONMENT",
    ] {
        command.env_remove(name);
    }
    command
        .env("PATH", path)
        .env("UV_PYTHON_INSTALL_DIR", tools.join("python"))
}
