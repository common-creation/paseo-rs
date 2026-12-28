//! Hands a folder or an agent link to the desktop app, which starts when it has to.
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::output::CliError;

const BUNDLE: &str = "Paseo.rs.app";
const EXECUTABLE: &str = "paseo-desktop";

/// The folder a first argument that names no command stands for (upstream `classifyInvocation`).
pub(crate) fn folder_argument(
    argument: &OsStr,
    cwd: &Path,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let given = Path::new(argument);
    let given = match (given.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => given.to_owned(),
    };
    let folder = cwd.join(given);
    folder.is_dir().then(|| normalized(&folder))
}

fn normalized(path: &Path) -> PathBuf {
    let mut parts = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts
}

/// The app this command came with.
fn own_app(executable: &Path) -> Option<PathBuf> {
    let folder = executable.parent()?;
    let bundle = folder.ancestors().nth(2);
    if let Some(bundle) = bundle.filter(|path| path.ends_with(BUNDLE)) {
        return Some(bundle.to_owned());
    }
    let app = folder.join(format!("{EXECUTABLE}{}", std::env::consts::EXE_SUFFIX));
    app.is_file().then_some(app)
}

fn macos_app(locations: &[PathBuf]) -> Option<PathBuf> {
    [BUNDLE, "Paseo.app"]
        .into_iter()
        .flat_map(|name| locations.iter().map(move |dir| dir.join(name)))
        .find(|path| path.exists())
}

fn installed_app() -> Option<PathBuf> {
    let (system, user): (&[&str], Option<PathBuf>) = match std::env::consts::OS {
        "macos" => {
            let mut locations = vec![PathBuf::from("/Applications")];
            if let Some(home) = std::env::home_dir() {
                locations.push(home.join("Applications"));
            }
            return macos_app(&locations);
        }
        "linux" => (
            &["/usr/bin/Paseo", "/opt/Paseo/Paseo"],
            std::env::home_dir().map(|p| p.join("Applications/Paseo.AppImage")),
        ),
        "windows" => (
            &[],
            std::env::var_os("LOCALAPPDATA")
                .filter(|p| !p.is_empty())
                .map(|p| PathBuf::from(p).join("Programs/Paseo/Paseo.exe")),
        ),
        _ => return None,
    };
    system
        .iter()
        .map(PathBuf::from)
        .chain(user)
        .find(|path| path.exists())
}

fn launch_plan<'a>(app: &'a Path, target: &'a OsStr) -> (&'a OsStr, Vec<&'a OsStr>) {
    if app.extension().is_none_or(|extension| extension != "app") {
        return (app.as_os_str(), vec![target]);
    }
    // -g keeps the terminal in front. The system hands a target to the app that already runs.
    let args = if app.ends_with(BUNDLE) {
        vec!["-g".as_ref(), "-a".as_ref(), app.as_os_str(), target]
    } else {
        // Upstream's app takes it from the arguments of a second instance.
        vec![
            "-n".as_ref(),
            "-g".as_ref(),
            "-a".as_ref(),
            app.as_os_str(),
            "--args".as_ref(),
            target,
        ]
    };
    (OsStr::new("open"), args)
}

/// `target` is an absolute folder or a `paseo://` link.
pub(crate) fn open(target: &OsStr) -> Result<(), CliError> {
    if std::env::var_os("PASEO_DESKTOP_CLI").as_deref() == Some(OsStr::new("1")) {
        return Err(CliError::unknown(
            "Cannot open Paseo Desktop while running in desktop CLI passthrough mode.",
        ));
    }
    let app = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|executable| own_app(&executable))
        .or_else(installed_app)
        .ok_or_else(|| {
            CliError::unknown("Paseo desktop app not found. Install it from https://github.com/common-creation/paseo-rs/releases")
        })?;
    let (program, args) = launch_plan(&app, target);
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("ELECTRON_RUN_AS_NODE")
        .env_remove("ELECTRON_NO_ATTACH_CONSOLE")
        .env_remove("PASEO_NODE_ENV");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x00000008 | 0x00000200);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|err| CliError::unknown(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_existing_folder_is_told_from_a_command() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let root = root.path();
        let project = root.join("work/project");
        std::fs::create_dir_all(&project)?;
        std::fs::write(root.join("notes.txt"), "")?;
        let folder = |argument: &str| folder_argument(OsStr::new(argument), &project, Some(root));
        for (argument, expected) in [
            (".", Some("work/project")),
            ("..", Some("work")),
            ("./../../work", Some("work")),
            ("~", Some("")),
            ("~/work/project/", Some("work/project")),
            ("missing", None),
            ("../../notes.txt", None),
        ] {
            let expected = expected.map(|path| root.join(path).components().collect::<PathBuf>());
            assert_eq!(folder(argument), expected, "{argument}");
        }
        assert_eq!(folder(root.to_str().unwrap()), Some(root.to_owned()));
        Ok(())
    }

    #[test]
    fn the_app_that_has_the_command_is_opened() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let bundle = root.path().join(BUNDLE);
        let bundled = bundle.join("Contents/MacOS/paseo-rs");
        assert_eq!(own_app(&bundled), Some(bundle));
        let command = root.path().join("paseo-rs");
        assert_eq!(own_app(&command), None);
        let name = format!("{EXECUTABLE}{}", std::env::consts::EXE_SUFFIX);
        let app = root.path().join(name);
        std::fs::write(&app, "")?;
        assert_eq!(own_app(&command), Some(app));
        Ok(())
    }

    #[test]
    fn macos_prefers_rust_bundle_before_upstream() -> std::io::Result<()> {
        let system = tempfile::tempdir()?;
        let user = tempfile::tempdir()?;
        let locations = [system.path().to_owned(), user.path().to_owned()];
        let upstream = system.path().join("Paseo.app");
        std::fs::create_dir(&upstream)?;
        assert_eq!(macos_app(&locations), Some(upstream));
        let rust = user.path().join(BUNDLE);
        std::fs::create_dir(&rust)?;
        assert_eq!(macos_app(&locations), Some(rust));
        Ok(())
    }

    #[test]
    fn desktop_launch_arguments() {
        let target = OsStr::new("paseo://h/server/agent/id");
        let ours = "/My Apps/Paseo.rs.app";
        let (program, args) = launch_plan(Path::new(ours), target);
        assert_eq!(program, "open");
        assert_eq!(
            args,
            ["-g", "-a", ours]
                .map(OsStr::new)
                .into_iter()
                .chain([target])
                .collect::<Vec<_>>()
        );
        let (program, args) = launch_plan(Path::new("/Applications/Paseo.app"), target);
        assert_eq!(program, "open");
        assert_eq!(args[..2], ["-n", "-g"].map(OsStr::new));
        assert_eq!(args[4..], [OsStr::new("--args"), target]);
        for app in ["/usr/bin/Paseo", "/opt/paseo-rs/paseo-desktop"] {
            let (program, args) = launch_plan(Path::new(app), target);
            assert_eq!(program, app);
            assert_eq!(args, [target]);
        }
    }
}
