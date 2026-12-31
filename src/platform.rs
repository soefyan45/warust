//! What differs between Linux, macOS and Windows: where the data lives, how a
//! file is opened or picked, the UTC offset, and OS randomness. Only tools
//! that ship with each OS are used (zenity/xdg-open on Linux, osascript and
//! `open` on macOS, PowerShell on Windows); no extra crates.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The data folder: `WARUST_DATA` if set; `./data` when it already holds
/// warust's files (running from a checkout); else the OS's per-user folder
/// (`~/.local/share/warust`, `~/Library/Application Support/warust`,
/// `%APPDATA%\warust`).
pub fn data_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = if let Some(dir) = std::env::var_os("WARUST_DATA") {
            PathBuf::from(dir)
        } else if ["sessions.json", "settings.json"].iter().any(|f| Path::new("data").join(f).is_file()) {
            PathBuf::from("data")
        } else {
            user_data_dir().unwrap_or_else(|| PathBuf::from("data"))
        };
        let _ = std::fs::create_dir_all(&dir);
        std::fs::canonicalize(&dir).unwrap_or(dir)
    })
}

fn user_data_dir() -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(windows) {
        env("APPDATA")?
    } else if cfg!(target_os = "macos") {
        env("HOME")?.join("Library").join("Application Support")
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|h| h.join(".local").join("share")))?
    };
    Some(base.join("warust"))
}

/// A command that, on Windows, opens no console window.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Run first in `main`: gives freed blocks over 1 MB straight back to the
/// system. glibc raises that limit by itself once big blocks are freed, and
/// then every thread that decoded a picture keeps up to 64 MB for later (#222).
pub fn return_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::ffi::c_int;
        unsafe extern "C" {
            fn mallopt(param: c_int, value: c_int) -> c_int;
        }
        const M_MMAP_THRESHOLD: c_int = -3;
        // SAFETY: glibc's own function with its documented arguments, called
        // before any other thread starts.
        if unsafe { mallopt(M_MMAP_THRESHOLD, 1 << 20) } == 0 {
            log::warn!("cannot set the malloc threshold");
        }
    }
}

/// The command that opens a file or link in its default app, outside Windows.
const OPENER: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

/// Starts `command` and leaves it running. A thread waits for its end: a
/// child nobody waits for stays behind as a zombie until warust quits (#222).
pub fn start(mut command: Command) -> std::io::Result<()> {
    let mut child = command.spawn()?;
    std::thread::Builder::new().name("wait-child".into()).spawn(move || child.wait()).map(drop)
}

/// Opens a file, folder or URL in the desktop's default app.
pub fn open(target: impl AsRef<OsStr>) {
    let target = target.as_ref();
    let mut opener = command(if cfg!(windows) { "cmd" } else { OPENER });
    if cfg!(windows) {
        // `start` treats its first quoted argument as the window title.
        opener.args(["/C", "start", ""]);
    }
    opener.arg(target);
    if let Err(e) = start(opener) {
        log::warn!("cannot open {}: {e}", target.to_string_lossy());
    }
}

/// Shows a file in the file manager, selected, without opening the file (#220).
/// Falls back to its folder when the file manager cannot select. Off the UI
/// thread: the call waits for the file manager to answer.
pub fn show_in_folder(file: PathBuf) {
    std::thread::spawn(move || {
        let shown = file.exists() && select_in_folder(&file);
        if let Some(folder) = file.parent().filter(|_| !shown) {
            open(folder);
        }
    });
}

#[cfg(windows)]
fn select_in_folder(file: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    // Explorer parses its own command line: only the path is quoted, and it
    // does not take the `\\?\` form that `canonicalize` gives.
    let path = file.to_string_lossy();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    command("explorer").raw_arg(format!("/select,\"{path}\"")).spawn().is_ok()
}

#[cfg(target_os = "macos")]
fn select_in_folder(file: &Path) -> bool {
    command("open").arg("-R").arg(file).status().is_ok_and(|s| s.success())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn select_in_folder(file: &Path) -> bool {
    command("dbus-send")
        .args(["--session", "--print-reply", "--reply-timeout=5000", "--dest=org.freedesktop.FileManager1"])
        .args(["/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
        .args([format!("array:string:{}", file_uri(file)), "string:".to_owned()])
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A `file://` URI with every reserved byte escaped; a bare comma would also
/// end the item in `dbus-send`'s array syntax.
#[cfg(not(any(windows, target_os = "macos")))]
fn file_uri(file: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = "file://".to_owned();
    for &b in file.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// Opens an http(s) link in the default browser. The link is never passed
/// through a shell (`cmd` would read `&` in a URL as a second command).
pub fn open_url(url: &str) {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) || url.chars().any(char::is_control) {
        return;
    }
    let mut opener = command(if cfg!(windows) { "rundll32" } else { OPENER });
    if cfg!(windows) {
        opener.arg("url.dll,FileProtocolHandler");
    }
    opener.arg(url);
    if let Err(e) = start(opener) {
        log::warn!("cannot open link: {e}");
    }
}

/// Asks for one file with the OS's dialog; blocks, so call it off the UI
/// thread. `None` when cancelled or when no dialog is available.
pub fn pick_file(title: &str, images_only: bool) -> Option<PathBuf> {
    let images: &[&str] = &["png", "jpg", "jpeg", "webp"];
    pick(title, images_only.then_some((crate::i18n::tr("Pictures", "Gambar"), images)))
}

/// Like `pick_file`, for the photos and videos WhatsApp sends with a preview.
pub fn pick_media(title: &str) -> Option<PathBuf> {
    pick(title, Some((crate::i18n::tr("Photos & videos", "Foto & video"), &["jpg", "jpeg", "png", "mp4", "m4v", "mov"])))
}

/// Asks where to save a copy named `name` with the OS's save dialog; blocks,
/// so call it off the UI thread. `None` when cancelled or unavailable (#167).
pub fn save_file_as(title: &str, name: &str) -> Option<PathBuf> {
    let output = if cfg!(windows) {
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.SaveFileDialog; \
             $d.Title = '{}'; $d.FileName = '{}'; if ($d.ShowDialog() -eq 'OK') {{ [Console]::OutputEncoding = [Text.Encoding]::UTF8; $d.FileName }}",
            powershell_quote(title),
            powershell_quote(name)
        );
        command("powershell").args(["-NoProfile", "-STA", "-Command", &script]).output()
    } else if cfg!(target_os = "macos") {
        let script = format!("POSIX path of (choose file name with prompt \"{}\" default name \"{}\")", applescript_quote(title), applescript_quote(name));
        command("osascript").args(["-e", &script]).output()
    } else {
        command("zenity").args(["--file-selection", "--save", "--confirm-overwrite", &format!("--title={title}"), &format!("--filename={name}")]).output()
    };
    let output = output.inspect_err(|e| log::warn!("save dialog failed: {e}")).ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']));
    (!path.as_os_str().is_empty()).then_some(path)
}

/// Saves a copy of `file` where the user picks, off the UI thread (#167).
pub fn save_copy(file: PathBuf, name: String) {
    std::thread::spawn(move || {
        let Some(dest) = save_file_as(crate::i18n::tr("Save a copy", "Simpan salinan"), &name) else { return };
        if let Err(e) = std::fs::copy(&file, &dest) {
            log::warn!("cannot save a copy: {e}");
        }
    });
}

/// The dialog itself, limited to `filter` (its label and extensions) when given.
fn pick(title: &str, filter: Option<(&str, &[&str])>) -> Option<PathBuf> {
    let output = if cfg!(windows) {
        let filter = filter
            .map(|(label, exts)| format!("$d.Filter = '{label}|{}';", exts.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";")))
            .unwrap_or_default();
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title = '{}'; {filter} if ($d.ShowDialog() -eq 'OK') {{ [Console]::OutputEncoding = [Text.Encoding]::UTF8; $d.FileName }}",
            powershell_quote(title)
        );
        command("powershell").args(["-NoProfile", "-STA", "-Command", &script]).output()
    } else if cfg!(target_os = "macos") {
        let kind = filter
            .map(|(_, exts)| format!(" of type {{{}}}", exts.iter().map(|e| format!("\"{e}\"")).collect::<Vec<_>>().join(", ")))
            .unwrap_or_default();
        let script = format!("POSIX path of (choose file with prompt \"{}\"{kind})", applescript_quote(title));
        command("osascript").args(["-e", &script]).output()
    } else {
        let mut zenity = command("zenity");
        zenity.args(["--file-selection", &format!("--title={title}")]);
        if let Some((label, exts)) = filter {
            zenity.arg(format!("--file-filter={label} | {}", exts.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(" ")));
        }
        zenity.output()
    };
    let output = output.inspect_err(|e| log::warn!("file dialog failed: {e}")).ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']));
    path.is_file().then_some(path)
}

/// The local UTC offset in seconds, asked once of the OS.
pub fn utc_offset() -> Option<i64> {
    if cfg!(windows) {
        let out = command("powershell")
            .args(["-NoProfile", "-Command", "[int][TimeZoneInfo]::Local.GetUtcOffset([DateTime]::Now).TotalSeconds"])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    } else {
        let out = command("date").arg("+%z").output().ok()?;
        parse_offset(String::from_utf8_lossy(&out.stdout).trim())
    }
}

/// `+0700` → 25200 seconds.
pub fn parse_offset(text: &str) -> Option<i64> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != 4 {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// Shows `count` unread messages on the app's taskbar or Dock icon; 0 hides
/// it. Linux: the Unity LauncherEntry signal (Ubuntu Dock, Dash to Dock, Dash
/// to Panel, Plasma), sent with `gdbus` for the `warust.desktop` entry.
/// macOS: the Dock badge. Windows: nothing yet; the window title has it.
pub fn set_unread_badge(count: u32) {
    #[cfg(target_os = "linux")]
    {
        let props = format!("{{'count': <int64 {count}>, 'count-visible': <{}>}}", count > 0);
        let mut emit = command("gdbus");
        emit.args([
            "emit",
            "--session",
            "--object-path",
            "/com/canonical/unity/launcherentry/warust",
            "--signal",
            "com.canonical.Unity.LauncherEntry.Update",
            "'application://warust.desktop'",
            &props,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        // Waited for on its own thread, so no zombie is left behind.
        std::thread::spawn(move || {
            if let Err(e) = emit.status() {
                log::debug!("unread badge not sent: {e}");
            }
        });
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSApplication;
        use objc2_foundation::NSString;
        // AppKit only from the main thread, where the UI runs.
        if let Some(mtm) = MainThreadMarker::new() {
            let label = (count > 0).then(|| NSString::from_str(&count.to_string()));
            NSApplication::sharedApplication(mtm).dockTile().setBadgeLabel(label.as_deref());
        }
    }
    #[cfg(windows)]
    let _ = count;
}

/// macOS: hides the app the way Cmd+H does (#134), so that a click on its
/// Dock icon, Cmd+Tab or a clicked notification shows it again; a window
/// hidden on its own would not come back that way. False elsewhere, where
/// the caller hides the window itself.
pub fn hide_app() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSApplication;
        // AppKit only from the main thread, where the UI runs.
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).hide(None);
            return true;
        }
    }
    false
}

/// macOS: shows the app again after [`hide_app`], in front. Nothing elsewhere.
pub fn unhide_app() {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::NSApplication;
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).unhide(None);
        }
    }
}

/// The window title with the unread count in front, as messaging apps do.
pub fn window_title(count: u32) -> String {
    if count == 0 { "warust".to_owned() } else { format!("({count}) warust") }
}

static HEADLESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// warust runs without a window (`warust --headless`, #208): no desktop
/// notifications and no self-updates. Set once, before the backend starts.
pub fn set_headless() {
    HEADLESS.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn headless() -> bool {
    HEADLESS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Fills `bytes` from the OS's secure random source.
pub fn random_bytes(bytes: &mut [u8]) -> bool {
    getrandom::fill(bytes).is_ok()
}

/// Text inside a single-quoted PowerShell string.
pub fn powershell_quote(text: &str) -> String {
    text.replace('\'', "''")
}

/// Text inside a double-quoted AppleScript string.
pub fn applescript_quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_started_command_leaves_no_zombie() {
        let mark = std::env::temp_dir().join(format!("warust-start-{}", std::process::id()));
        let mut shell = command("sh");
        shell.args(["-c", "echo $$ > \"$0\""]).arg(&mark);
        start(shell).expect("starts");
        let ended = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            // The entry in /proc goes only once the child has been waited for.
            std::fs::read_to_string(&mark).ok().and_then(|pid| pid.trim().parse::<u32>().ok()).is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists())
        });
        let _ = std::fs::remove_file(&mark);
        assert!(ended);
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    #[test]
    fn file_uri_escapes_what_dbus_send_would_split() {
        assert_eq!(file_uri(Path::new("/a b/x,1 (é).zip")), "file:///a%20b/x%2C1%20%28%C3%A9%29.zip");
    }

    #[test]
    fn helpers() {
        assert_eq!(parse_offset("+0700"), Some(25200));
        assert_eq!(parse_offset("-0230"), Some(-9000));
        assert_eq!(parse_offset("WIB"), None);
        assert_eq!(powershell_quote("it's"), "it''s");
        assert_eq!(applescript_quote(r#"a "b" \c"#), r#"a \"b\" \\c"#);
        assert_eq!(window_title(0), "warust");
        assert_eq!(window_title(12), "(12) warust");
        let mut a = [0u8; 16];
        let mut b = [0u8; 16];
        assert!(random_bytes(&mut a) && random_bytes(&mut b) && a != b);
    }
}
