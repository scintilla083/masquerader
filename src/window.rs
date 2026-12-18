//! Opens the interface: a browser tab or a small separate window without browser controls.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
};

use tokio::process::{Child, Command};

#[cfg(not(any(windows, target_os = "macos")))]
const BROWSERS: &[&str] = &[
    "google-chrome",
    "chromium",
    "chromium-browser",
    "brave-browser",
    "microsoft-edge",
];
#[cfg(target_os = "macos")]
const BROWSERS: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];
/// Relative to the program folders. Edge is a part of Windows, so it is the last resort.
#[cfg(windows)]
const BROWSERS: &[&str] = &[
    r"Google\Chrome\Application\chrome.exe",
    r"Chromium\Application\chrome.exe",
    r"BraveSoftware\Brave-Browser\Application\brave.exe",
    r"Microsoft\Edge\Application\msedge.exe",
];
const DEFAULT_SCREEN: (u32, u32) = (1920, 1080);

pub fn open_tab(address: &str) {
    // No browser is not an error: the address is printed to the terminal.
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = quiet(opener).arg(address).spawn();
}

/// A window in the lower right quarter of the screen. The own profile keeps it separate from
/// the user's browser, so the process ends together with the window.
pub async fn open_app(address: &str, profile: &Path) -> Option<Child> {
    let (width, height) = screen_size().await.unwrap_or(DEFAULT_SCREEN);
    let (width, height) = (width / 2, height / 2);
    browsers().iter().find_map(|browser| {
        quiet(browser)
            .arg(format!("--app={address}/mini"))
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--window-size={width},{height}"))
            .arg(format!("--window-position={width},{height}"))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
            ])
            .spawn()
            .ok()
    })
}

#[cfg(not(windows))]
fn browsers() -> Vec<PathBuf> {
    BROWSERS.iter().map(PathBuf::from).collect()
}

#[cfg(windows)]
fn browsers() -> Vec<PathBuf> {
    let folders: Vec<_> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    let in_folders = |browser| folders.iter().map(move |folder| folder.join(browser));
    BROWSERS.iter().flat_map(in_folders).collect()
}

fn quiet(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(windows)]
async fn screen_size() -> Option<(u32, u32)> {
    #[link(name = "user32")]
    unsafe extern "system" {
        safe fn GetSystemMetrics(index: i32) -> i32;
    }
    // SM_CXSCREEN and SM_CYSCREEN, scaled like the sizes Chrome takes. Zero means failure.
    let side = |index| {
        u32::try_from(GetSystemMetrics(index))
            .ok()
            .filter(|side| *side > 0)
    };
    Some((side(0)?, side(1)?))
}

#[cfg(target_os = "macos")]
async fn screen_size() -> Option<(u32, u32)> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        safe fn CGMainDisplayID() -> u32;
        safe fn CGDisplayPixelsWide(display: u32) -> usize;
        safe fn CGDisplayPixelsHigh(display: u32) -> usize;
    }
    let display = CGMainDisplayID();
    let side = |side: usize| u32::try_from(side).ok().filter(|side| *side > 0);
    Some((
        side(CGDisplayPixelsWide(display))?,
        side(CGDisplayPixelsHigh(display))?,
    ))
}

#[cfg(not(any(windows, target_os = "macos")))]
async fn screen_size() -> Option<(u32, u32)> {
    let output = Command::new("xrandr")
        .arg("--current")
        .output()
        .await
        .ok()?;
    parse_screen(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(not(any(windows, target_os = "macos")))]
/// Takes the primary screen, or the first connected one: `eDP-1 connected primary 1920x1080+0+0`.
fn parse_screen(report: &str) -> Option<(u32, u32)> {
    let screens = || report.lines().filter(|line| line.contains(" connected"));
    let line = screens()
        .find(|line| line.contains(" primary "))
        .or_else(|| screens().next())?;
    line.split(' ').find_map(|word| {
        let (width, height) = word.split_once('+')?.0.split_once('x')?;
        Some((width.parse().ok()?, height.parse().ok()?))
    })
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
mod tests {
    use super::*;

    #[test]
    fn finds_primary_screen() {
        let report = "Screen 0: minimum 320 x 200\nHDMI-1 connected 2560x1440+1920+0 (normal)\n\
                      eDP-1 connected primary 1920x1080+0+0 (normal) 344mm x 193mm\n";
        assert_eq!(parse_screen(report), Some((1920, 1080)));
        assert_eq!(parse_screen("HDMI-1 disconnected (normal)"), None);
    }
}
