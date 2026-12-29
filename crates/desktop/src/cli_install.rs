//! Puts the `paseo-rs` command that comes with the app on the user's `PATH` (upstream
//! `integrations/cli-install`).
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::i18n::tr;
use crate::state::{Onboarding, State};

#[derive(Default)]
pub(crate) struct CliInstall {
    /// None when the app comes without the command.
    paths: Option<Paths>,
    pub(crate) installed: bool,
}

struct Paths {
    bundled: PathBuf,
    home: PathBuf,
}

impl CliInstall {
    pub(crate) fn available(&self) -> bool {
        self.paths.is_some()
    }

    /// The command next to the running app.
    pub(crate) fn find() -> Self {
        let paths = || {
            let name = format!("paseo-rs{}", std::env::consts::EXE_SUFFIX);
            let bundled = std::env::current_exe().ok()?.with_file_name(name);
            let home = std::env::home_dir()?;
            bundled.is_file().then_some(Paths { bundled, home })
        };
        let mut install = Self {
            paths: paths(),
            installed: false,
        };
        install.refresh();
        install
    }

    pub(crate) fn refresh(&mut self) {
        let paths = self.paths.as_ref();
        self.installed = paths.is_some_and(|paths| exists(&paths.target()));
    }

    fn set(&mut self, install: bool) -> io::Result<()> {
        let Some(paths) = &self.paths else {
            return Ok(());
        };
        let result = if install {
            paths.install().map(|()| {
                let shell = std::env::var_os("SHELL");
                let path = std::env::var_os("PATH").unwrap_or_default();
                if let Err(error) = add_to_path(&paths.home, shell.as_deref(), &path) {
                    eprintln!("paseo-desktop: could not add ~/.local/bin to PATH: {error}");
                }
            })
        } else {
            paths.uninstall()
        };
        self.refresh();
        result
    }
}

impl Paths {
    fn target(&self) -> PathBuf {
        let name = if cfg!(windows) {
            "paseo-rs.cmd"
        } else {
            "paseo-rs"
        };
        self.home.join(".local/bin").join(name)
    }

    fn install(&self) -> io::Result<()> {
        let target = self.target();
        if let Some(folder) = target.parent() {
            std::fs::create_dir_all(folder)?;
        }
        if exists(&target) {
            std::fs::remove_file(&target)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&self.bundled, &target)?;
        #[cfg(not(unix))]
        std::fs::write(&target, trampoline(&self.bundled))?;
        Ok(())
    }

    /// Removes only what [`Paths::install`] made.
    fn uninstall(&self) -> io::Result<()> {
        let target = self.target();
        #[cfg(unix)]
        let own = std::fs::read_link(&target).is_ok_and(|link| link == self.bundled);
        #[cfg(not(unix))]
        let own =
            std::fs::read(&target).is_ok_and(|text| text == trampoline(&self.bundled).into_bytes());
        if own {
            std::fs::remove_file(target)?;
        }
        Ok(())
    }
}

/// Also when a link leads nowhere.
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

#[cfg(any(test, not(unix)))]
fn trampoline(bundled: &Path) -> String {
    [
        "@echo off",
        &format!("set \"BUNDLED_CLI={}\"", bundled.display()),
        "if not exist \"%BUNDLED_CLI%\" (",
        "  echo Paseo.rs CLI not found at %BUNDLED_CLI% - is Paseo.rs installed? 1>&2",
        "  exit /b 1",
        ")",
        "\"%BUNDLED_CLI%\" %*",
        "exit /b %errorlevel%",
    ]
    .join("\r\n")
}

/// Adds `~/.local/bin` to the `PATH` of the user's shell, unless it seems to be there.
fn add_to_path(home: &Path, shell: Option<&OsStr>, path: &OsStr) -> io::Result<()> {
    let bin = home.join(".local/bin");
    if cfg!(windows) || std::env::split_paths(path).any(|entry| entry == bin) {
        return Ok(());
    }
    let shell = shell.and_then(|shell| Path::new(shell).file_name());
    let export = "export PATH=\"$HOME/.local/bin:$PATH\"";
    let (file, line) = match shell.and_then(OsStr::to_str) {
        Some("zsh") => (".zshrc", export),
        Some("bash") if cfg!(target_os = "macos") => (".bash_profile", export),
        Some("bash") => (".bashrc", export),
        Some("fish") => (".config/fish/config.fish", "fish_add_path $HOME/.local/bin"),
        _ => return Ok(()),
    };
    let file = home.join(file);
    match std::fs::read(&file) {
        Ok(text) if String::from_utf8_lossy(&text).contains(".local/bin") => return Ok(()),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut file = std::fs::File::options()
        .append(true)
        .create(true)
        .open(file)?;
    write!(file, "\n# Added by Paseo\n{line}\n")
}

pub(crate) fn toggle(state: &mut State) {
    set(state, !state.cli_install.installed);
}

/// Whether that worked. A command that the app did not install stays, which counts as done.
pub(crate) fn set(state: &mut State, install: bool) -> bool {
    let result = state.cli_install.set(install);
    let done = result.is_ok() && state.cli_install.installed >= install;
    let message = match result {
        Err(_) if install => "Paseo CLI をインストールできません。",
        Err(_) => "Paseo CLI をアンインストールできません。",
        Ok(()) if !install && state.cli_install.installed => {
            "Paseo がインストールしていない paseo-rs コマンドは残しました。アンインストールするには手動で削除してください。"
        }
        Ok(()) => return done,
    };
    let message = tr(state.settings.lang(), message);
    if !done && state.onboarding == Onboarding::Orchestration {
        // Setup stays open, above the toasts.
        state.onboarding_setup.errors.push(message.to_owned());
    } else {
        crate::sidebar_archive::toast(state, message);
    }
    done
}

/// A command that was not installed.
pub(crate) fn sample(home: PathBuf) -> CliInstall {
    CliInstall {
        paths: Some(Paths {
            bundled: home.join("app/paseo-rs"),
            home,
        }),
        installed: false,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_installed_and_only_the_own_one_removed() {
        let home = tempfile::tempdir().unwrap();
        let mut state = State::default();
        state.cli_install = sample(home.path().to_owned());
        let target = home.path().join(".local/bin/paseo-rs");
        toggle(&mut state);
        assert!(state.cli_install.installed);
        assert_eq!(
            std::fs::read_link(&target).unwrap(),
            home.path().join("app/paseo-rs")
        );
        toggle(&mut state);
        assert!(!state.cli_install.installed && !exists(&target));
        assert!(crate::sidebar_archive::take_toast(&mut state).is_none());

        std::fs::write(&target, "another").unwrap();
        state.cli_install.refresh();
        toggle(&mut state);
        assert!(state.cli_install.installed);
        assert_eq!(std::fs::read(&target).unwrap(), b"another");
        assert!(crate::sidebar_archive::take_toast(&mut state).is_some());
    }

    #[test]
    fn the_shell_finds_the_command_once() {
        let home = tempfile::tempdir().unwrap();
        let shell = Some(OsStr::new("/bin/zsh"));
        let file = home.path().join(".zshrc");
        let bin = home.path().join(".local/bin");
        add_to_path(home.path(), shell, bin.as_os_str()).unwrap();
        add_to_path(home.path(), None, OsStr::new("/bin")).unwrap();
        assert!(!file.exists());
        std::fs::write(&file, "alias a=b").unwrap();
        for _ in 0..2 {
            add_to_path(home.path(), shell, OsStr::new("/bin")).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "alias a=b\n# Added by Paseo\nexport PATH=\"$HOME/.local/bin:$PATH\"\n"
        );
    }

    #[test]
    fn the_windows_command_calls_the_bundled_one() {
        let text = trampoline(Path::new(r"C:\Paseo\paseo-rs.exe"));
        assert!(text.contains("set \"BUNDLED_CLI=C:\\Paseo\\paseo-rs.exe\"\r\n"));
        assert!(text.contains("\"%BUNDLED_CLI%\" %*\r\n"));
    }
}
