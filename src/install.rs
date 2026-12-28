//! Puts the app where Windows expects programs, and takes it away again. The exe is its own
//! installer: named "LectureNexus-Setup.exe", it installs itself when it is opened. Everything is for
//! the current user only, so no administrator is needed.

use crate::config;
use crate::connect::{credentials, keys};
use crate::{app, ask_box, info_box};
use anyhow::{Context, Result, bail, ensure};
use directories::UserDirs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const AUTHOR: &str = env!("CARGO_PKG_AUTHORS");
const APP: &str = "LectureNexus";
const EXE: &str = "LectureNexus.exe";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// What Windows starts when the user signs in.
const AT_SIGN_IN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Where an installed app leaves its traces.
struct Places {
    folder: PathBuf,
    /// In the start menu and on the desktop.
    shortcuts: Vec<PathBuf>,
    /// The entry in the list of installed apps.
    entry: String,
}

impl Places {
    fn of_this_user() -> Result<Self> {
        let folder = |name: &str| std::env::var_os(name).map(PathBuf::from).with_context(|| format!("{name} is not set"));
        let name = format!("{APP}.lnk");
        let mut shortcuts = vec![folder("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs").join(&name)];
        shortcuts.extend(UserDirs::new().and_then(|u| Some(u.desktop_dir()?.join(&name))));
        Ok(Self {
            folder: folder("LOCALAPPDATA")?.join("Programs").join(APP),
            shortcuts,
            entry: format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{APP}"),
        })
    }

    fn exe(&self) -> PathBuf {
        self.folder.join(EXE)
    }

    fn install(&self, from: &Path) -> Result<()> {
        std::fs::create_dir_all(&self.folder).with_context(|| format!("Cannot create {}", self.folder.display()))?;
        let exe = self.exe();
        if !is_same(from, &exe) {
            let part = exe.with_extension("part");
            std::fs::copy(from, &part).context("Cannot copy the app")?;
            swap(&part, &exe)?;
        }
        for shortcut in &self.shortcuts {
            write_shortcut(shortcut, &exe)?;
        }
        let size = exe.metadata()?.len() / 1024;
        let quoted = format!("\"{}\"", exe.display());
        let texts = [
            ("DisplayName", APP.to_owned()),
            ("DisplayVersion", VERSION.to_owned()),
            ("Publisher", AUTHOR.to_owned()),
            ("DisplayIcon", quoted.clone()),
            ("InstallLocation", self.folder.display().to_string()),
            ("UninstallString", format!("{quoted} uninstall")),
            ("QuietUninstallString", format!("{quoted} uninstall --quiet")),
        ];
        for (name, text) in texts {
            write_text(&self.entry, name, &text)?;
        }
        for (name, number) in [("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", size as u32)] {
            write_value(&self.entry, name, REG_DWORD, &number.to_le_bytes())?;
        }
        Ok(())
    }

    /// Leaves the notes, the settings and the keys alone.
    fn uninstall(&self) -> Result<()> {
        for shortcut in &self.shortcuts {
            // One that opens another copy of the app is not ours.
            if read_shortcut(shortcut).is_ok_and(|target| is_same(&target, &self.exe())) {
                std::fs::remove_file(shortcut).with_context(|| format!("Cannot remove {}", shortcut.display()))?;
            }
        }
        delete_key(&self.entry);
        let _ = std::fs::remove_file(self.exe().with_extension("old.exe"));
        if std::env::current_exe().is_ok_and(|own| is_same(&own, &self.exe())) {
            // A program cannot delete itself while it runs, so somebody else does it a little later.
            // Without /s, the folder is only removed if nothing else is in it.
            let (exe, folder) = (self.exe(), &self.folder);
            let later = format!("/D /C ping -n 4 127.0.0.1 >nul & del \"{}\" & rd \"{}\"", exe.display(), folder.display());
            Command::new("cmd").raw_arg(later).creation_flags(CREATE_NO_WINDOW).current_dir(r"C:\").spawn()?;
        } else if self.exe().exists() {
            std::fs::remove_file(self.exe()).context("The app cannot be removed while it runs")?;
            let _ = std::fs::remove_dir(&self.folder);
        }
        Ok(())
    }
}

/// Whether two paths are the same file, which need not exist.
fn is_same(a: &Path, b: &Path) -> bool {
    let plain = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_owned()).to_string_lossy().to_lowercase();
    plain(a) == plain(b)
}

/// Puts `new` in the place of `exe`, which may be running. Windows lets a running program be renamed,
/// but not deleted, so the old one stays until `tidy_up`.
pub fn swap(new: &Path, exe: &Path) -> Result<()> {
    let old = exe.with_extension("old.exe");
    let _ = std::fs::remove_file(&old);
    if exe.exists() {
        std::fs::rename(exe, &old).context("Cannot replace the app")?;
    }
    if let Err(e) = std::fs::rename(new, exe) {
        // The old one has to work again.
        let _ = std::fs::rename(&old, exe);
        return Err(e).context("Cannot put the new app in its place");
    }
    Ok(())
}

/// Finishes an update that replaced this exe.
pub fn tidy_up() {
    let Ok(own) = std::env::current_exe() else { return };
    let _ = std::fs::remove_file(own.with_extension("old.exe"));
    if let Ok(places) = Places::of_this_user()
        && is_same(&own, &places.exe())
        && read_text(&places.entry, "DisplayVersion").is_some_and(|v| v != VERSION)
        && let Err(e) = write_text(&places.entry, "Publisher", AUTHOR)
            .and_then(|()| write_text(&places.entry, "DisplayVersion", VERSION))
    {
        tracing::warn!("Windows shows an old version number: {e:#}");
    }
}

/// Whether the app is installed, for the settings page.
pub fn is_installed() -> bool {
    Places::of_this_user().is_ok_and(|p| p.exe().is_file())
}

pub fn install() -> Result<()> {
    Places::of_this_user()?.install(&std::env::current_exe()?)?;
    // It may have been switched on for the copy in the Downloads folder.
    if starts_at_sign_in() {
        start_at_sign_in(true)?;
    }
    tracing::info!("Installed {VERSION}");
    Ok(())
}

/// Whether the exe has the name of an installer.
pub fn is_setup() -> bool {
    let name = std::env::current_exe().ok().and_then(|p| Some(p.file_stem()?.to_string_lossy().to_lowercase()));
    // Browsers number a file that was downloaded twice: "LectureNexus-Setup (1).exe".
    name.is_some_and(|n| n.split(" (").next().is_some_and(|n| n.ends_with("setup")))
}

/// Installs with a question before and starts the app.
pub fn set_up() -> Result<()> {
    let places = Places::of_this_user()?;
    let what = if places.exe().exists() { "Update" } else { "Install" };
    let text = format!(
        "{what} LectureNexus {VERSION}?\n\nIt goes to {}, with shortcuts in the start menu and on the desktop. \
         You can remove it under Installed apps at any time.",
        places.folder.display()
    );
    if ask_box(&text, true) {
        install()?;
        Command::new(places.exe()).spawn().context("It is installed, but does not start")?;
    }
    Ok(())
}

pub fn uninstall(quiet: bool) -> Result<()> {
    let text = "Remove LectureNexus from this PC?\n\nYour notes, transcripts and videos stay where they are.";
    if !quiet && !ask_box(text, true) {
        return Ok(());
    }
    if !app::ask_to_leave()? {
        bail!("LectureNexus is still recording or working on a file. Finish that first, then remove it");
    }
    let places = Places::of_this_user()?;
    let more = "Also delete your settings, the AI keys and the Notion connection?\n\n\
                Choose No if you may install it again.";
    if !quiet && ask_box(more, false) {
        keys::forget_all()?;
        credentials::delete(credentials::NOTION)?;
        let dirs = config::project_dirs()?;
        for folder in [dirs.data_local_dir(), dirs.config_dir()] {
            if folder.exists() {
                std::fs::remove_dir_all(folder).with_context(|| format!("Cannot remove {}", folder.display()))?;
            }
        }
    }
    start_at_sign_in(false)?;
    delete_key(&format!(r"Software\Classes\AppUserModelId\{APP}"));
    places.uninstall()?;
    if !quiet {
        info_box("LectureNexus is removed. Your notes are still there.");
    }
    Ok(())
}

/// Whether Windows starts this app when the user signs in.
pub fn starts_at_sign_in() -> bool {
    read_text(AT_SIGN_IN, APP).is_some()
}

pub fn start_at_sign_in(on: bool) -> Result<()> {
    if !on {
        delete_value(AT_SIGN_IN, APP);
        return Ok(());
    }
    // The installed one stays where it is, this one may be in the Downloads folder.
    let installed = Places::of_this_user()?.exe();
    let exe = if installed.is_file() { installed } else { std::env::current_exe()? };
    write_text(AT_SIGN_IN, APP, &format!("\"{}\" --tray", exe.display()))
}

fn write_shortcut(shortcut: &Path, exe: &Path) -> Result<()> {
    std::fs::create_dir_all(shortcut.parent().context("No folder for the shortcut")?)?;
    wasapi::initialize_mta().ok()?;
    // SAFETY: plain COM calls with strings that outlive them.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(exe.parent().unwrap_or(exe).as_os_str()))?;
        link.SetDescription(&HSTRING::from("Notes from lectures and meetings"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(shortcut.as_os_str()), true)?;
    }
    Ok(())
}

fn read_shortcut(shortcut: &Path) -> Result<PathBuf> {
    ensure!(shortcut.is_file(), "There is no shortcut");
    wasapi::initialize_mta().ok()?;
    let mut path = [0u16; 1024];
    // SAFETY: as above, and `path` tells its size.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(&HSTRING::from(shortcut.as_os_str()), Default::default())?;
        link.GetPath(&mut path, std::ptr::null_mut(), 0)?;
    }
    let end = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    Ok(PathBuf::from(String::from_utf16_lossy(&path[..end])))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn write_text(key: &str, name: &str, text: &str) -> Result<()> {
    let bytes: Vec<u8> = wide(text).iter().flat_map(|c| c.to_le_bytes()).collect();
    write_value(key, name, REG_SZ, &bytes)
}

/// All keys are below those of the current user.
fn write_value(key: &str, name: &str, kind: REG_VALUE_TYPE, bytes: &[u8]) -> Result<()> {
    let (key, name) = (wide(key), wide(name));
    // SAFETY: both strings are NUL-terminated, and `bytes` tells its size.
    let code = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), kind, bytes.as_ptr().cast(), bytes.len() as u32)
    };
    ensure!(code == 0, "Windows error {code}");
    Ok(())
}

fn read_text(key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let mut text = [0u16; 1024];
    let mut size = std::mem::size_of_val(&text) as u32;
    // SAFETY: as above, and `size` is that of `text`.
    let code = unsafe {
        let text = text.as_mut_ptr().cast();
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), text, &mut size)
    };
    let end = text.iter().position(|c| *c == 0)?;
    (code == 0).then(|| String::from_utf16_lossy(&text[..end]))
}

/// Does nothing if there is none.
fn delete_key(key: &str) {
    // SAFETY: the string is NUL-terminated and outlives the call.
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) };
}

fn delete_value(key: &str, name: &str) {
    // SAFETY: as above.
    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_replaces_and_leaves_nothing_behind() {
        let root = std::env::temp_dir().join(format!("lecturenexus-install-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let places = Places {
            folder: root.join("Programs & more").join(APP),
            shortcuts: vec![root.join("menu/a.lnk"), root.join("desk/a.lnk"), root.join("desk/other.lnk")],
            entry: format!(r"Software\LectureNexus-test-{}", std::process::id()),
        };
        let from = root.join("download.exe");
        for text in ["one", "two"] {
            std::fs::write(&from, text).unwrap();
            places.install(&from).unwrap();
            assert_eq!(std::fs::read_to_string(places.exe()).unwrap(), text);
        }
        assert_eq!(std::fs::read_to_string(places.exe().with_extension("old.exe")).unwrap(), "one");
        assert!(is_same(&read_shortcut(&places.shortcuts[0]).unwrap(), &places.exe()));
        assert_eq!(read_text(&places.entry, "DisplayVersion").as_deref(), Some(VERSION));
        assert_eq!(read_text(&places.entry, "Publisher").as_deref(), Some("Dikshant Chitara (DC27)"));
        assert!(read_text(&places.entry, "UninstallString").unwrap().ends_with("LectureNexus.exe\" uninstall"));
        // A shortcut that the user made for another copy stays.
        write_shortcut(&places.shortcuts[2], &from).unwrap();
        places.uninstall().unwrap();
        assert!(!places.folder.exists() && !places.shortcuts[0].exists() && places.shortcuts[2].exists());
        assert_eq!(read_text(&places.entry, "DisplayVersion"), None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
