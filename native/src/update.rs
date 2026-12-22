//! Updates. The program asks GitHub for the newest release, and when there is
//! one, fetches the build for this system and swaps it in for the running file.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const REPO: &str = "justynroberts/turntablist";

/// This program's version. A test can pretend to be an older one.
pub fn current() -> String {
    std::env::var("TURNTABLIST_PRETEND_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string())
}

/// The name of this system's file in a release.
fn asset_name() -> Option<&'static str> {
    if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("turntablist-windows-x86_64.exe")
    } else if cfg!(target_os = "macos") {
        Some("turntablist-macos-universal")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("turntablist-linux-x86_64")
    } else {
        None
    }
}

fn agent() -> Result<ureq::Agent, String> {
    let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
    Ok(ureq::AgentBuilder::new().tls_connector(Arc::new(tls)).timeout_connect(Duration::from_secs(10)).user_agent("turntablist-updater").build())
}

fn parts(version: &str) -> Vec<u32> {
    version.trim().trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// A newer release, and where this system's build of it is.
#[derive(Clone)]
pub struct Found {
    pub version: String,
    url: String,
}

/// Ask GitHub for the newest release. `None` when this one is already it.
pub fn check() -> Result<Option<Found>, String> {
    let asset = asset_name().ok_or("There is no build for this kind of computer.")?;
    let reply = agent()?
        .get(&format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    let json: serde_json::Value = reply.into_json().map_err(|e| e.to_string())?;
    let tag = json["tag_name"].as_str().ok_or("The reply named no version.")?;
    if parts(tag) <= parts(&current()) {
        return Ok(None);
    }
    let url = json["assets"]
        .as_array()
        .and_then(|all| all.iter().find(|a| a["name"] == asset))
        .and_then(|a| a["browser_download_url"].as_str())
        .ok_or("That release has no build for this system yet.")?;
    // Only ever fetch from this project's own releases.
    if !url.starts_with(&format!("https://github.com/{REPO}/releases/download/")) {
        return Err("The release pointed somewhere unexpected.".into());
    }
    Ok(Some(Found { version: tag.trim_start_matches('v').to_string(), url: url.to_string() }))
}

/// Fetch the new build and put it in place of the running program. The
/// running copy carries on until it is restarted.
pub fn install(found: &Found) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let fetched: PathBuf = exe.with_extension("update");
    let reply = agent()?.get(&found.url).call().map_err(|e| e.to_string())?;
    let mut file = std::fs::File::create(&fetched).map_err(|e| e.to_string())?;
    let size = std::io::copy(&mut reply.into_reader(), &mut file).map_err(|e| e.to_string())?;
    drop(file);
    if size < 1_000_000 {
        let _ = std::fs::remove_file(&fetched);
        return Err("The download was cut short.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fetched, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    let swapped = self_replace::self_replace(&fetched).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&fetched);
    swapped
}

/// Start the program afresh. The caller then closes this copy.
pub fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
    }
}

/// What the window shows about updates.
pub enum State {
    Nothing,
    Available(Found),
    Installing(String),
    Ready(String),
    Failed(String),
}

pub enum Event {
    Found(Found),
    Installed(String),
    Failed(String),
}

/// `turntablist --update`: check, install and say what happened, with no window.
pub fn run_from_command_line() -> Result<(), Box<dyn std::error::Error>> {
    println!("This is version {}.", current());
    match check()? {
        None => println!("It is the newest."),
        Some(found) => {
            println!("Version {} is out. Fetching it.", found.version);
            install(&found)?;
            println!("Updated to {}. Start Turntablist again to use it.", found.version);
        }
    }
    Ok(())
}
