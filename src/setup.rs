//! Installs the app for everyone on this PC, updates it and removes it. The
//! .exe is its own installer.
//!
//! It goes to Program Files, which only an administrator can change. That
//! matters because the app itself runs as administrator now and then.

use std::ffi::c_void;
use std::io;
use std::mem::zeroed;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows_sys::Win32::System::Com::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::core::{GUID, HRESULT, PCWSTR};

use crate::adapters::{reg_string, wide};
use crate::to_wide;
use crate::winproxy::write_value;

/// Copies this .exe to Program Files. Needs administrator rights.
pub const INSTALL_FLAG: &str = "--install";
/// Comes after `INSTALL_FLAG`, and adds a shortcut on the desktop.
pub const DESKTOP_FLAG: &str = "--desktop";
/// What Windows starts from its list of apps.
pub const UNINSTALL_FLAG: &str = "--uninstall";
/// The part of it that needs administrator rights.
pub const REMOVE_FLAG: &str = "--remove";
/// Tells the installed copy that it was just installed.
pub const WELCOME_FLAG: &str = "--welcome";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const NAME: &str = "Netconf";
const PROGRAM: &str = "netconf.exe";
/// The entry in the list of apps in the Windows settings.
const ENTRY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Netconf";
/// What the app remembers for one person.
const CHOICES: &str = r"Software\Netconf";

fn folder(id: &GUID) -> io::Result<PathBuf> {
    unsafe {
        let mut path = null_mut();
        let result = SHGetKnownFolderPath(id, 0, null_mut(), &mut path);
        let text = wide(path);
        CoTaskMemFree(path.cast());
        check(result).map(|()| text.into())
    }
}

/// Where the installed copy is, or would be.
pub fn target() -> io::Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?.join(NAME).join(PROGRAM))
}

/// Shortcuts for everyone: in the Start menu, and on the desktop.
fn shortcuts() -> io::Result<[PathBuf; 2]> {
    let file = format!("{NAME}.lnk");
    Ok([
        folder(&FOLDERID_CommonPrograms)?.join(&file),
        folder(&FOLDERID_PublicDesktop)?.join(&file),
    ])
}

/// The version of the installed copy, if there is one.
pub fn installed() -> Option<String> {
    let version = reg_string(HKEY_LOCAL_MACHINE, ENTRY, "DisplayVersion")?;
    target().is_ok_and(|t| t.is_file()).then_some(version)
}

/// Whether this process runs the installed copy.
pub fn is_installed_copy() -> bool {
    let same = |a: &Path, b: &Path| {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    };
    matches!((std::env::current_exe(), target()), (Ok(this), Ok(target)) if same(&this, &target))
}

/// Whether this .exe is newer than `version`.
pub fn is_newer_than(version: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse().unwrap_or(0)).collect::<Vec<u32>>();
    parts(VERSION) > parts(version)
}

/// Installs this .exe, also over an older copy.
pub fn install(desktop: bool) -> io::Result<()> {
    let program = target()?;
    let home = program.parent().unwrap_or(&program);
    std::fs::create_dir_all(home)?;
    let (new, old) = (home.join("netconf.new"), home.join("netconf.old"));
    // Reading and writing leaves out the mark that a browser puts on a
    // download. With it, Windows would warn at each start.
    let content = std::fs::read(std::env::current_exe()?)?;
    std::fs::write(&new, &content)?;
    // A program that is running can't be replaced, but it can be renamed.
    _ = std::fs::remove_file(&old);
    let replaces = program.exists();
    if replaces {
        std::fs::rename(&program, &old)?;
    }
    if let Err(error) = std::fs::rename(&new, &program) {
        if replaces {
            _ = std::fs::rename(&old, &program);
        }
        return Err(error);
    }
    if replaces && std::fs::remove_file(&old).is_err() {
        let old = to_wide(&old.to_string_lossy());
        unsafe { MoveFileExW(old.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    }

    let [menu, on_desktop] = shortcuts()?;
    let icon = icon();
    create_shortcut(&menu, &program, &icon)?;
    if desktop {
        create_shortcut(&on_desktop, &program, &icon)?;
    }
    let texts = [
        ("DisplayName", NAME.to_string()),
        ("Publisher", "Fadi Abi Khalil".into()),
        ("DisplayIcon", format!("{},{}", icon.0, icon.1)),
        ("InstallLocation", home.display().to_string()),
        ("UninstallString", format!("\"{}\" {UNINSTALL_FLAG}", program.display())),
        ("URLInfoAbout", env!("CARGO_PKG_REPOSITORY").into()),
        // Written last, because it is what makes the app count as installed.
        ("DisplayVersion", VERSION.into()),
    ];
    let numbers =
        [("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", content.len() as u32 / 1024)];
    for (name, value) in numbers {
        write_value(HKEY_LOCAL_MACHINE, ENTRY, name, REG_DWORD, &[value])?;
    }
    for (name, text) in texts {
        write_value(HKEY_LOCAL_MACHINE, ENTRY, name, REG_SZ, &to_wide(&text))?;
    }
    Ok(())
}

/// Takes the app off this PC. The .exe goes a moment after this process ends.
pub fn remove() -> io::Result<()> {
    let program = target()?;
    for shortcut in shortcuts()? {
        delete(&shortcut)?;
    }
    if let Some(home) = program.parent() {
        // Left behind only when an update was cut short.
        _ = std::fs::remove_file(home.join("netconf.new"));
        _ = std::fs::remove_file(home.join("netconf.old"));
    }
    if program.exists() {
        delete_later(&program)?;
    }
    delete_key(HKEY_LOCAL_MACHINE, ENTRY)
}

/// Forgets what the app remembers for this person.
pub fn forget_choices() -> io::Result<()> {
    delete_key(HKEY_CURRENT_USER, CHOICES)
}

fn delete(file: &Path) -> io::Result<()> {
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn delete_key(root: HKEY, path: &str) -> io::Result<()> {
    match unsafe { RegDeleteTreeW(root, to_wide(path).as_ptr()) } {
        ERROR_SUCCESS => Ok(()),
        code => match io::Error::from_raw_os_error(code as i32) {
            error if error.kind() == io::ErrorKind::NotFound => Ok(()),
            error => Err(error),
        },
    }
}

/// A program can't delete itself while it runs, so the command prompt of
/// Windows tries for half a minute.
fn delete_later(program: &Path) -> io::Result<()> {
    let mut system = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) };
    let system = PathBuf::from(String::from_utf16_lossy(&system[..length as usize]));
    let file = program.display();
    let home = program.parent().unwrap_or(program).display();
    // Without /s, the folder only goes when nothing else is in it.
    let line = format!(
        "/d /c \"for /l %i in (1,1,30) do if exist \"{file}\" \
         (ping -n 2 127.0.0.1 >nul & del /f /q \"{file}\") & rmdir \"{home}\"\""
    );
    Command::new(system.join("cmd.exe"))
        .raw_arg(line)
        // Not the folder that has to go.
        .current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
}

/// The file and number of Windows' own network icon.
fn icon() -> (String, i32) {
    unsafe {
        let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..zeroed() };
        SHGetStockIconInfo(SIID_MYNETWORK, SHGSI_ICONLOCATION, &mut info);
        (wide(info.szPath.as_ptr()), info.iIcon)
    }
}

fn check(result: HRESULT) -> io::Result<()> {
    if result < 0 { Err(io::Error::from_raw_os_error(result)) } else { Ok(()) }
}

/// A COM object, which is a pointer to a table of functions.
struct Object(*mut *const *const c_void);

impl Object {
    /// Safety: the number and type have to match the interface.
    unsafe fn method<F: Copy>(&self, number: usize) -> F {
        unsafe { std::mem::transmute_copy(&*(*self.0).add(number)) }
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        type Release = unsafe extern "system" fn(*mut *const *const c_void) -> u32;
        unsafe { self.method::<Release>(2)(self.0) };
    }
}

fn create_shortcut(file: &Path, program: &Path, icon: &(String, i32)) -> io::Result<()> {
    const SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
    const I_SHELL_LINK: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    const I_PERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);
    type This = *mut *const *const c_void;
    type QueryInterface = unsafe extern "system" fn(This, *const GUID, *mut This) -> HRESULT;
    type SetText = unsafe extern "system" fn(This, PCWSTR) -> HRESULT;
    type SetTextAndNumber = unsafe extern "system" fn(This, PCWSTR, i32) -> HRESULT;

    let text = |path: &Path| to_wide(&path.to_string_lossy());
    unsafe {
        // Harmless when this thread uses COM already.
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut link: This = null_mut();
        let out = (&raw mut link).cast();
        check(CoCreateInstance(&SHELL_LINK, null_mut(), CLSCTX_INPROC_SERVER, &I_SHELL_LINK, out))?;
        let link = Object(link);
        let about = to_wide(env!("CARGO_PKG_DESCRIPTION"));
        check(link.method::<SetText>(7)(link.0, about.as_ptr()))?;
        let picture = to_wide(&icon.0);
        check(link.method::<SetTextAndNumber>(17)(link.0, picture.as_ptr(), icon.1))?;
        check(link.method::<SetText>(20)(link.0, text(program).as_ptr()))?;
        let mut target: This = null_mut();
        check(link.method::<QueryInterface>(0)(link.0, &I_PERSIST_FILE, &mut target))?;
        let target = Object(target);
        check(target.method::<SetTextAndNumber>(6)(target.0, text(file).as_ptr(), 1))
    }
}
