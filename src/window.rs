//! Opens the interface: a browser tab or a small separate window without browser controls.

use std::{path::Path, process::Stdio};

use tokio::process::{Child, Command};

const BROWSERS: &[&str] = &[
    "google-chrome",
    "chromium",
    "chromium-browser",
    "brave-browser",
    "microsoft-edge",
];
const DEFAULT_SCREEN: (u32, u32) = (1920, 1080);

pub fn open_tab(address: &str) {
    // No browser is not an error: the address is printed to the terminal.
    let _ = quiet("xdg-open").arg(address).spawn();
}

/// A window in the lower right quarter of the screen. The own profile keeps it separate from
/// the user's browser, so the process ends together with the window.
pub async fn open_app(address: &str, profile: &Path) -> Option<Child> {
    let (width, height) = screen_size().await.unwrap_or(DEFAULT_SCREEN);
    let (width, height) = (width / 2, height / 2);
    BROWSERS.iter().find_map(|browser| {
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

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

async fn screen_size() -> Option<(u32, u32)> {
    let output = Command::new("xrandr")
        .arg("--current")
        .output()
        .await
        .ok()?;
    parse_screen(&String::from_utf8_lossy(&output.stdout))
}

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

#[cfg(test)]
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
