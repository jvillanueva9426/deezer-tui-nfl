//! Self-update from GitHub releases.
//!
//! Distribution packages build without the `self-update` feature: the release
//! check and the installer are then left out of the binary (no request to
//! GitHub, no update prompt, no `sudo`). A binary a package manager installed
//! never offers updates either, whatever the build.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// Remove any `.old` executable left behind after a Windows self-update.
pub fn cleanup_old_binary() {
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let mut old = exe.into_os_string();
        old.push(".old");
        let _ = std::fs::remove_file(PathBuf::from(old));
    }
}

/// Whether to look for a newer release at startup.
pub fn enabled(skip_update_check: bool) -> bool {
    cfg!(feature = "self-update")
        && !skip_update_check
        && !std::env::current_exe().is_ok_and(|exe| installed_by_package_manager(&exe))
}

/// Package managers deliver updates themselves, and overwriting a file they
/// track breaks their checksums. `~/.local/bin` (install.sh) and
/// `/usr/local/bin` are not theirs. `current_exe` is the resolved path, so a
/// Homebrew symlink in `/usr/local/bin` shows up under its `Cellar`.
fn installed_by_package_manager(exe: &Path) -> bool {
    #[cfg(windows)]
    {
        // Only treat Windows package managers (Scoop, Chocolatey, Store/WindowsApps)
        // as externally managed. Our own MSI installs to `C:\Program Files\Deezer TUI\`
        // and supports in-app updates via UAC elevation.
        let exe_lower = exe.to_string_lossy().to_ascii_lowercase();
        if exe_lower.contains("\\windowsapps\\")
            || exe_lower.contains("\\scoop\\apps\\")
            || exe_lower.contains("\\programdata\\chocolatey\\")
        {
            return true;
        }
    }
    const PREFIXES: [&str; 11] = [
        "/usr/bin",
        "/usr/sbin",
        "/usr/lib",
        "/usr/libexec",
        "/bin",
        "/sbin",
        "/opt/homebrew",
        "/usr/local/Cellar",
        "/home/linuxbrew/.linuxbrew",
        "/nix/store",
        "/snap",
    ];
    PREFIXES.iter().any(|prefix| exe.starts_with(prefix))
}

#[cfg(feature = "self-update")]
const RELEASE_REPO: &str = "jvillanueva9426/deezer-tui-nfl";
#[cfg(feature = "self-update")]
const MAX_UPDATE_BYTES: usize = 50 * 1024 * 1024; // 50 MiB

/// Check GitHub for a newer release. Returns (version, download_url) if newer.
#[cfg(feature = "self-update")]
pub async fn check() -> Option<(String, String)> {
    let url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases/latest");

    let client = reqwest::Client::builder()
        .user_agent("deezer-tui")
        .https_only(true)
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .ok()?;

    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: serde_json::Value = resp.json().await.ok()?;

    let tag = json["tag_name"].as_str()?;
    let remote_version = tag.strip_prefix('v').unwrap_or(tag);
    let current_version = env!("CARGO_PKG_VERSION");

    if !version_is_newer(remote_version, current_version) {
        return None;
    }

    // Select correct asset for this platform
    let asset_name = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "deezer-tui-linux-x86_64",
        ("linux", "aarch64") => "deezer-tui-linux-aarch64",
        ("macos", _) => "deezer-tui-macos-universal",
        ("windows", "x86_64") => "deezer-tui-windows-x86_64.exe",
        ("windows", "aarch64") => "deezer-tui-windows-aarch64.exe",
        _ => return None,
    };

    let assets = json["assets"].as_array()?;
    let download_url = assets
        .iter()
        .find(|a| a["name"].as_str() == Some(asset_name))
        .and_then(|a| a["browser_download_url"].as_str())
        .map(String::from)?;

    Some((remote_version.to_string(), download_url))
}

#[cfg(not(feature = "self-update"))]
pub async fn check() -> Option<(String, String)> {
    None
}

/// Simple semver comparison: returns true if `remote` > `current`.
#[cfg(feature = "self-update")]
fn version_is_newer(remote: &str, current: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32) {
        let parts: Vec<u32> = s.split('.').filter_map(|p| p.parse().ok()).collect();
        (
            parts.first().copied().unwrap_or(0),
            parts.get(1).copied().unwrap_or(0),
            parts.get(2).copied().unwrap_or(0),
        )
    };
    parse(remote) > parse(current)
}

/// Download the new binary and replace the current executable.
/// Returns the path of the installed binary.
///
/// The download goes next to the binary when its directory is writable (the
/// rename is then atomic), otherwise into a private directory `sudo install`
/// copies from. Never through a fixed path in a shared directory, where
/// another user could plant a file or symlink before `sudo` runs.
#[cfg(feature = "self-update")]
pub async fn install(download_url: &str) -> Result<PathBuf> {
    let expected_prefix = format!("https://github.com/{RELEASE_REPO}/releases/download/");
    if !download_url.starts_with(&expected_prefix) {
        anyhow::bail!("Refusing to download update from untrusted URL");
    }

    let current_exe = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("Cannot determine current binary path: {e}"))?;

    let client = reqwest::Client::builder()
        .user_agent("deezer-tui")
        .https_only(true)
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let mut resp = client.get(download_url).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("Download failed: HTTP {}", resp.status());
    }
    if let Some(len) = resp.content_length() {
        if len as usize > MAX_UPDATE_BYTES {
            anyhow::bail!("Update binary exceeds maximum allowed size ({len} bytes)");
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if bytes.len() + chunk.len() > MAX_UPDATE_BYTES {
            anyhow::bail!("Update binary exceeds maximum allowed size");
        }
        bytes.extend_from_slice(&chunk);
    }

    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid binary path"))?;
    if let Ok(staged) = write_new_file(exe_dir, &bytes) {
        #[cfg(windows)]
        {
            // Windows does not allow overwriting a running executable directly,
            // but it does allow renaming it out of the way first.
            let mut backup = current_exe.as_os_str().to_os_string();
            backup.push(".old");
            let backup_path = PathBuf::from(backup);
            let _ = std::fs::remove_file(&backup_path);
            if let Err(e) = std::fs::rename(&current_exe, &backup_path) {
                let _ = std::fs::remove_file(&staged);
                anyhow::bail!("Cannot move current binary {}: {e}", current_exe.display());
            }
            if let Err(e) = std::fs::rename(&staged, &current_exe) {
                let _ = std::fs::rename(&backup_path, &current_exe);
                let _ = std::fs::remove_file(&staged);
                anyhow::bail!("Cannot replace {}: {e}", current_exe.display());
            }
            return Ok(current_exe);
        }
        #[cfg(not(windows))]
        {
            if let Err(e) = std::fs::rename(&staged, &current_exe) {
                let _ = std::fs::remove_file(&staged);
                anyhow::bail!("Cannot replace {}: {e}", current_exe.display());
            }
            return Ok(current_exe);
        }
    }

    #[cfg(unix)]
    {
        // The binary's directory is not ours (e.g. /usr/local/bin): stage the
        // download in a private directory and let sudo copy it into place.
        let private_dir = private_temp_dir()?;
        let result = write_new_file(&private_dir, &bytes)
            .map_err(anyhow::Error::from)
            .and_then(|staged| sudo_install(&staged, &current_exe));
        let _ = std::fs::remove_dir_all(&private_dir);
        result.map(|()| current_exe)
    }

    #[cfg(windows)]
    {
        // The binary's directory requires administrator rights (e.g.
        // `C:\Program Files\Deezer TUI\`): stage the download in a private
        // temp directory and swap it into place with a UAC-elevated helper.
        let private_dir = private_temp_dir()?;
        let result = write_new_file(&private_dir, &bytes)
            .map_err(anyhow::Error::from)
            .and_then(|staged| windows_elevated_install(&staged, &current_exe));
        let _ = std::fs::remove_dir_all(&private_dir);
        result.map(|()| current_exe)
    }

    #[cfg(not(any(unix, windows)))]
    anyhow::bail!(
        "Cannot write to {} (check directory permissions)",
        exe_dir.display()
    )
}

#[cfg(not(feature = "self-update"))]
pub async fn install(_download_url: &str) -> Result<PathBuf> {
    anyhow::bail!("built without self-update")
}

/// A name no other process uses, for the files created below.
#[cfg(feature = "self-update")]
fn unique_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(".deezer-tui-update-{}-{nanos}", std::process::id())
}

/// Create a new executable file in `dir` and write `data` to it. Fails rather
/// than open anything already there, symlinks included.
#[cfg(feature = "self-update")]
fn write_new_file(dir: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;

    let path = dir.join(unique_name());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o755);
    }
    let mut file = options.open(&path)?;
    if let Err(e) = file.write_all(data).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// A fresh directory only the current user can enter.
#[cfg(all(feature = "self-update", any(unix, windows, test)))]
fn private_temp_dir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(unique_name());
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|e| anyhow::anyhow!("Cannot create a private temp directory: {e}"))?;
    Ok(dir)
}

/// Copy `staged` over `target` with `sudo install`. Re-opens /dev/tty so sudo
/// can prompt for a password even though the TUI redirected stdin/stdout.
#[cfg(all(feature = "self-update", unix))]
fn sudo_install(staged: &Path, target: &Path) -> Result<()> {
    eprintln!("{}", crate::i18n::t().update_sudo_prompt);

    let tty_in = std::fs::File::open("/dev/tty")
        .map_err(|e| anyhow::anyhow!("Cannot open /dev/tty for sudo prompt: {e}"))?;
    let tty_out = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .map_err(|e| anyhow::anyhow!("Cannot open /dev/tty for sudo output: {e}"))?;

    let status = std::process::Command::new("/usr/bin/sudo")
        .arg("/usr/bin/install")
        .arg("-m")
        .arg("755")
        .arg("--")
        .arg(staged)
        .arg(target)
        .stdin(std::process::Stdio::from(tty_in))
        .stdout(std::process::Stdio::from(tty_out.try_clone()?))
        .stderr(std::process::Stdio::from(tty_out))
        .status()?;
    if !status.success() {
        anyhow::bail!("sudo install failed (exit code: {:?})", status.code());
    }
    Ok(())
}

/// Swap `staged` into `target` using an elevated PowerShell helper via
/// `ShellExecuteExW` (`runas` verb, which triggers the native Windows UAC prompt).
#[cfg(all(feature = "self-update", windows))]
fn windows_elevated_install(staged: &Path, target: &Path) -> Result<()> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let ps_quote = |p: &Path| p.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $src = '{}'; \
         $dst = '{}'; \
         $old = \"$dst.old\"; \
         if (Test-Path -LiteralPath $old) {{ Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue }}; \
         Move-Item -LiteralPath $dst -Destination $old -Force; \
         try {{ Move-Item -LiteralPath $src -Destination $dst -Force }} \
         catch {{ Move-Item -LiteralPath $old -Destination $dst -Force -ErrorAction SilentlyContinue; throw }}",
        ps_quote(staged),
        ps_quote(target),
    );

    // Encode as UTF-16LE base64 for PowerShell's `-EncodedCommand` so paths
    // with spaces or special characters are passed unambiguously.
    let utf16_bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let encoded = base64_encode(&utf16_bytes);
    let params = format!("-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {encoded}");
    let params_wide: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: w!("powershell.exe"),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        ShellExecuteExW(&mut sei).map_err(|e| {
            anyhow::anyhow!("Administrator permission is required to update {}: {e}", target.display())
        })?;
        let h_proc = sei.hProcess;
        if h_proc.is_invalid() {
            anyhow::bail!("Elevated update process did not return a handle");
        }
        WaitForSingleObject(h_proc, INFINITE);
        let mut exit_code = 1u32;
        let got_code = GetExitCodeProcess(h_proc, &mut exit_code).is_ok();
        let _ = CloseHandle(h_proc);
        if !got_code || exit_code != 0 {
            anyhow::bail!("Elevated update failed (exit code: {exit_code})");
        }
    }

    Ok(())
}

/// Minimal standard Base64 encoder for PowerShell `-EncodedCommand` (avoids
/// adding a crate dependency to `deezer-tui`).
#[cfg(all(feature = "self-update", windows))]
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_manager_prefixes_turn_the_offer_off() {
        for exe in [
            "/usr/bin/deezer-tui",
            "/opt/homebrew/Cellar/deezer-tui/1.0/bin/deezer-tui",
            "/usr/local/Cellar/deezer-tui/1.0/bin/deezer-tui",
            "/nix/store/abc-deezer-tui/bin/deezer-tui",
        ] {
            assert!(installed_by_package_manager(Path::new(exe)), "{exe}");
        }
        for exe in [
            "/home/me/.local/bin/deezer-tui",
            "/usr/local/bin/deezer-tui",
            "/usr/binaries/deezer-tui",
        ] {
            assert!(!installed_by_package_manager(Path::new(exe)), "{exe}");
        }
        #[cfg(windows)]
        {
            assert!(!installed_by_package_manager(Path::new(
                r"C:\Program Files\Deezer TUI\deezer-tui.exe"
            )));
            assert!(installed_by_package_manager(Path::new(
                r"C:\Users\me\scoop\apps\deezer-tui\current\deezer-tui.exe"
            )));
        }
    }

    #[cfg(feature = "self-update")]
    #[test]
    fn compares_versions_numerically() {
        assert!(version_is_newer("1.10.0", "1.9.9"));
        assert!(!version_is_newer("1.9.9", "1.10.0"));
        assert!(!version_is_newer("1.2.3", "1.2.3"));
    }

    #[cfg(feature = "self-update")]
    #[test]
    fn stages_the_download_in_a_private_directory() {
        let dir = private_temp_dir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let staged = write_new_file(&dir, b"new binary").unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"new binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&staged).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode & 0o100, 0o100, "executable");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
