mod client;
mod completions;
mod daemon;
mod favorites_cache;
mod i18n;
mod ipc;
#[cfg(target_os = "linux")]
mod mpris;
mod protocol;
mod release_notes;
mod self_update;
mod terminal_text;
mod theme;
#[cfg(windows)]
mod tray;
mod ui;
mod web_login;

use std::fs;

use anyhow::Result;
use tracing_subscriber::EnvFilter;

use crate::ipc::IpcStream;
use crate::protocol::{send_line, Command};
use crate::terminal_text::sanitize;

/// Initialize file-based logging (no-op if RUST_LOG is not set).
fn init_logging(filename: &str) {
    if std::env::var("RUST_LOG").is_ok() {
        let path = std::env::temp_dir().join(filename);
        if let Ok(log_file) = fs::File::create(path) {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::from_default_env())
                .with_target(false)
                .with_file(true)
                .with_line_number(true)
                .with_writer(log_file)
                .with_ansi(false)
                .try_init();
        }
    }
}

fn print_help() {
    println!("deezer-tui — Terminal-based Deezer player");
    println!();
    println!("Usage: deezer-tui [OPTIONS]");
    println!();
    println!("Options:");
    println!("  -p, --toggle              Toggle play/pause");
    println!("      --play                Resume playback");
    println!("      --pause               Pause playback");
    println!("      --stop                Stop playback");
    println!("  -n, --next                Skip to next track");
    println!("  -b, --prev                Go to previous track");
    println!("  -s, --status              Show current playback status");
    println!("      --json                Format status output as JSON");
    println!("      --volume <0-100>      Set volume percentage");
    println!("      --volume-up [STEP]    Increase volume (default: 5%)");
    println!("      --volume-down [STEP]  Decrease volume (default: 5%)");
    println!("      --seek <SECS>         Seek to absolute position in seconds");
    println!("      --seek-forward [SECS] Seek forward by seconds (default: 5s)");
    println!("      --seek-backward [SECS]Seek backward by seconds (default: 5s)");
    println!("      --shuffle             Toggle shuffle mode");
    println!("      --repeat              Cycle repeat mode (off -> queue -> track)");
    println!("      --like                Add currently playing track to favorites");
    println!("      --dislike             Dislike currently playing track");
    println!(
        "      --completions <SHELL> Generate shell completions (bash, zsh, fish, powershell)"
    );
    #[cfg(windows)]
    println!("      --no-wt               Run in current terminal instead of Windows Terminal profile");
    println!("  -q, --quit                Stop the daemon");
    println!("  -v, --version             Show version info");
    println!("  -h, --help                Show this help message");
}

fn print_version() {
    println!(
        "deezer-tui {} ({}/{})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    println!("License:      WTFPL");
    println!("Author:       Tatayoyoh");
    println!("Windows port: jvillanueva9426 (https://github.com/jvillanueva9426/deezer-tui-nfl)");
    println!("GitHub:       https://github.com/Tatayoyoh/deezer-tui");
}

fn main() -> Result<()> {
    // Clean up any leftover backup executable from a previous Windows self-update
    self_update::cleanup_old_binary();

    // Initialize i18n: config override > system locale > English
    let config = deezer_core::Config::load();
    let locale = config
        .language
        .as_deref()
        .and_then(i18n::Locale::from_str)
        .unwrap_or_else(i18n::detect_locale);
    i18n::set(locale);

    // Check for flags
    let args: Vec<String> = std::env::args().collect();

    // Internal flag used by the Windows `deezer://` URI handler to deliver the
    // OAuth/ARL callback safely without spawning a `.cmd` batch script.
    if let Some(pos) = args.iter().position(|a| a == "--auth-callback") {
        if let (Some(auth_file), Some(raw_url)) = (args.get(pos + 1), args.get(pos + 2)) {
            return web_login::handle_auth_callback(std::path::Path::new(auth_file), raw_url);
        }
        return Ok(());
    }

    // Internal flag used on Windows to spawn the detached background daemon.
    if args.iter().any(|a| a == "--daemon") {
        init_logging("deezer-daemon.log");
        let rt = build_daemon_runtime()?;
        return rt.block_on(async {
            let mut d = daemon::Daemon::new()?;
            d.run().await
        });
    }

    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return Ok(());
    }

    if args.iter().any(|a| a == "-v" || a == "--version") {
        print_version();
        return Ok(());
    }

    // Shell completions generator
    if let Some(pos) = args.iter().position(|a| a == "--completions") {
        if let Some(shell) = args.get(pos + 1) {
            completions::generate_completions(shell);
            return Ok(());
        } else {
            eprintln!(
                "Error: --completions requires a shell argument (bash, zsh, fish, powershell)"
            );
            std::process::exit(1);
        }
    }

    if args.iter().any(|a| a == "-q" || a == "--quit") {
        return handle_quit();
    }

    // Status query
    if args
        .iter()
        .any(|a| a == "-s" || a == "--status" || a == "--current")
    {
        let json = args.iter().any(|a| a == "--json" || a == "-j");
        return handle_status(json);
    }

    // Volume controls
    if let Some(pos) = args.iter().position(|a| a == "--volume") {
        if let Some(val_str) = args.get(pos + 1) {
            if let Ok(val) = val_str.parse::<f32>() {
                let volume = (val / 100.0).clamp(0.0, 1.0);
                return send_command_to_daemon(Command::SetVolume { volume });
            } else {
                eprintln!("Error: --volume requires a number between 0 and 100");
                std::process::exit(1);
            }
        } else {
            eprintln!("Error: --volume requires a percentage value (0-100)");
            std::process::exit(1);
        }
    }

    if let Some(pos) = args.iter().position(|a| a == "--volume-up") {
        let step = args
            .get(pos + 1)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(5.0)
            / 100.0;
        if let Ok(Some(s)) = fetch_daemon_snapshot() {
            let volume = (s.volume + step).clamp(0.0, 1.0);
            return send_command_to_daemon(Command::SetVolume { volume });
        } else {
            eprintln!("deezer-tui: no daemon running");
            return Ok(());
        }
    }

    if let Some(pos) = args.iter().position(|a| a == "--volume-down") {
        let step = args
            .get(pos + 1)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(5.0)
            / 100.0;
        if let Ok(Some(s)) = fetch_daemon_snapshot() {
            let volume = (s.volume - step).clamp(0.0, 1.0);
            return send_command_to_daemon(Command::SetVolume { volume });
        } else {
            eprintln!("deezer-tui: no daemon running");
            return Ok(());
        }
    }

    // Seek controls
    if let Some(pos) = args.iter().position(|a| a == "--seek") {
        if let Some(secs_str) = args.get(pos + 1) {
            if let Ok(secs) = secs_str.parse::<u64>() {
                return send_command_to_daemon(Command::SeekAbsolute { secs });
            }
        }
        eprintln!("Error: --seek requires seconds as a positive integer");
        std::process::exit(1);
    }

    if let Some(pos) = args.iter().position(|a| a == "--seek-forward") {
        let secs = args
            .get(pos + 1)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(5);
        return send_command_to_daemon(Command::SeekForward { secs });
    }

    if let Some(pos) = args.iter().position(|a| a == "--seek-backward") {
        let secs = args
            .get(pos + 1)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(5);
        return send_command_to_daemon(Command::SeekBackward { secs });
    }

    // Playback controls
    if args.iter().any(|a| a == "--play") {
        if let Ok(Some(s)) = fetch_daemon_snapshot() {
            // Only Paused resumes: toggling while Loading would pause the
            // track that is still buffering.
            if s.status == deezer_core::player::state::PlaybackStatus::Paused {
                return send_command_to_daemon(Command::TogglePause);
            }
            return Ok(());
        } else {
            eprintln!("deezer-tui: no daemon running");
            return Ok(());
        }
    }

    if args.iter().any(|a| a == "--pause") {
        if let Ok(Some(s)) = fetch_daemon_snapshot() {
            if s.status == deezer_core::player::state::PlaybackStatus::Playing {
                return send_command_to_daemon(Command::TogglePause);
            }
            return Ok(());
        } else {
            eprintln!("deezer-tui: no daemon running");
            return Ok(());
        }
    }

    if args.iter().any(|a| a == "--stop") {
        return send_command_to_daemon(Command::Stop);
    }

    if args.iter().any(|a| a == "-n" || a == "--next") {
        return send_command_to_daemon(Command::NextTrack);
    }
    if args.iter().any(|a| a == "-b" || a == "--prev") {
        return send_command_to_daemon(Command::PrevTrack);
    }
    if args.iter().any(|a| a == "-p" || a == "--toggle") {
        return send_command_to_daemon(Command::TogglePause);
    }
    if args
        .iter()
        .any(|a| a == "--shuffle" || a == "--toggle-shuffle")
    {
        return send_command_to_daemon(Command::ToggleShuffle);
    }
    if args
        .iter()
        .any(|a| a == "--repeat" || a == "--cycle-repeat")
    {
        return send_command_to_daemon(Command::CycleRepeat);
    }

    if args.iter().any(|a| a == "--like") {
        if let Ok(Some(s)) = fetch_daemon_snapshot() {
            if let Some(track) = s.current_track {
                return send_command_to_daemon(Command::AddFavorite {
                    track_id: track.track_id,
                });
            } else {
                eprintln!("deezer-tui: no track is currently playing");
                return Ok(());
            }
        } else {
            eprintln!("deezer-tui: no daemon running");
            return Ok(());
        }
    }

    if args.iter().any(|a| a == "--dislike") {
        if let Ok(Some(s)) = fetch_daemon_snapshot() {
            if let Some(track) = s.current_track {
                return send_command_to_daemon(Command::DislikeTrack {
                    track_id: track.track_id,
                });
            } else {
                eprintln!("deezer-tui: no track is currently playing");
                return Ok(());
            }
        } else {
            eprintln!("deezer-tui: no daemon running");
            return Ok(());
        }
    }

    #[cfg(windows)]
    if maybe_relaunch_in_wt_profile(&args, &config) {
        return Ok(());
    }

    let show_updated = args.iter().any(|a| a == "--updated");

    // Try to connect to an existing daemon
    if ipc::is_daemon_running() {
        // Daemon is running — launch as client
        init_logging("deezer-tui.log");
        let rt = build_client_runtime()?;
        rt.block_on(async {
            let mut client = client::Client::connect().await?;
            client.run(show_updated).await
        })
    } else {
        // No daemon running — start background daemon, then attach as client
        #[cfg(unix)]
        {
            start_with_fork(show_updated)
        }
        #[cfg(windows)]
        {
            start_with_spawn(show_updated)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let rt = build_daemon_runtime()?;
            rt.block_on(async {
                let mut d = daemon::Daemon::new()?;
                d.run().await
            })
        }
    }
}

/// Build a runtime for the TUI client and one-shot commands.
/// Needs a real worker thread: the main loop blocks the thread it runs on
/// inside crossterm's synchronous `event::poll`, which would otherwise starve
/// the background daemon-socket reader task on a current-thread runtime.
fn build_client_runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?)
}

/// Build a multi-thread runtime for the daemon with a limited worker pool.
/// 2 workers is enough for concurrent API calls + background tasks.
fn build_daemon_runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?)
}

/// Fetch a single snapshot from the daemon (if alive).
fn fetch_daemon_snapshot() -> Result<Option<crate::protocol::DaemonSnapshot>> {
    let rt = build_client_runtime()?;
    rt.block_on(async {
        use crate::protocol::read_line;
        match IpcStream::connect().await {
            Ok(stream) => {
                let (read_half, _write_half) = stream.into_split();
                let mut reader = tokio::io::BufReader::new(read_half);
                let snap = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    read_line::<crate::protocol::ServerMessage, _>(&mut reader),
                )
                .await;

                match snap {
                    Ok(Ok(Some(crate::protocol::ServerMessage::Snapshot(s)))) => Ok(Some(s)),
                    _ => Ok(None),
                }
            }
            Err(_) => Ok(None),
        }
    })
}

fn format_time(secs: u64) -> String {
    let m = secs / 60;
    let s = secs % 60;
    format!("{m:02}:{s:02}")
}

/// Handle `deezer-tui -s` / `--status`: query daemon and format now-playing status.
fn handle_status(json: bool) -> Result<()> {
    match fetch_daemon_snapshot()? {
        Some(s) => {
            if json {
                let json_val = serde_json::json!({
                    "status": match s.status {
                        deezer_core::player::state::PlaybackStatus::Playing => "playing",
                        deezer_core::player::state::PlaybackStatus::Paused => "paused",
                        deezer_core::player::state::PlaybackStatus::Stopped => "stopped",
                        deezer_core::player::state::PlaybackStatus::Loading => "loading",
                    },
                    "track": s.current_track.as_ref().map(|t| serde_json::json!({
                        "id": t.track_id,
                        "title": t.title,
                        "artist": t.artist,
                        "album": t.album,
                        "duration": t.duration,
                    })),
                    "position_secs": s.position_secs,
                    "duration_secs": s.duration_secs,
                    "volume": s.volume,
                    "volume_percent": (s.volume * 100.0).round() as u32,
                    "shuffle": s.shuffle,
                    "repeat": match s.repeat {
                        deezer_core::player::state::RepeatMode::Off => "off",
                        deezer_core::player::state::RepeatMode::Queue => "queue",
                        deezer_core::player::state::RepeatMode::Track => "track",
                    },
                    "quality": s.quality.as_api_format(),
                });
                println!("{}", serde_json::to_string_pretty(&json_val)?);
            } else {
                // Track metadata comes from the API and is printed raw into
                // status bars — strip control characters first.
                let meta = s
                    .current_track
                    .as_ref()
                    .map(|t| (sanitize(&t.title), sanitize(&t.artist)));
                match (&s.status, meta) {
                    (
                        deezer_core::player::state::PlaybackStatus::Playing,
                        Some((title, artist)),
                    ) => {
                        let pos = format_time(s.position_secs);
                        let dur = format_time(s.duration_secs);
                        println!("▶ {title} — {artist} [{pos}/{dur}]");
                    }
                    (deezer_core::player::state::PlaybackStatus::Paused, Some((title, artist))) => {
                        let pos = format_time(s.position_secs);
                        let dur = format_time(s.duration_secs);
                        println!("⏸ {title} — {artist} [{pos}/{dur}]");
                    }
                    (
                        deezer_core::player::state::PlaybackStatus::Loading,
                        Some((title, artist)),
                    ) => {
                        println!("⏳ {title} — {artist}");
                    }
                    _ => {
                        println!("⏹ Stopped");
                    }
                }
            }
        }
        None => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({ "status": "offline", "error": "no daemon running" })
                );
            } else {
                eprintln!("deezer-tui: no daemon running");
            }
            // Non-zero exit so scripts can tell "offline" from "stopped".
            std::process::exit(1);
        }
    }
    Ok(())
}

/// Send a single command to the daemon and exit.
fn send_command_to_daemon(cmd: Command) -> Result<()> {
    let rt = build_client_runtime()?;
    rt.block_on(async {
        match IpcStream::connect().await {
            Ok(stream) => {
                let (read_half, mut write_half) = stream.into_split();
                if let Err(e) = send_line(&mut write_half, &cmd).await {
                    eprintln!("deezer-tui: failed to send command: {e}");
                    return Ok(());
                }
                // Wait briefly for the post-command snapshot so the daemon is
                // guaranteed to have processed our command before we close the
                // IPC stream (especially important on Windows Named Pipes).
                let mut reader = tokio::io::BufReader::new(read_half);
                let _ = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                    let _ = crate::protocol::read_line::<crate::protocol::ServerMessage, _>(
                        &mut reader,
                    )
                    .await;
                    let _ = crate::protocol::read_line::<crate::protocol::ServerMessage, _>(
                        &mut reader,
                    )
                    .await;
                })
                .await;
            }
            Err(_) => {
                eprintln!("deezer-tui: no daemon running");
            }
        }
        Ok(())
    })
}

/// Handle `deezer-tui -q` / `--quit`: connect to daemon and send shutdown.
fn handle_quit() -> Result<()> {
    let rt = build_client_runtime()?;
    rt.block_on(async {
        use tokio::io::AsyncReadExt;
        match IpcStream::connect().await {
            Ok(mut stream) => {
                if let Err(e) = send_line(&mut stream, &Command::Shutdown).await {
                    eprintln!("deezer-tui: failed to send shutdown: {e}");
                    return Ok(());
                }
                // Drain all data until EOF (daemon sends snapshots before closing)
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf).await {
                            Ok(0) => break, // EOF — daemon closed
                            Ok(_) => continue,
                            Err(_) => break,
                        }
                    }
                })
                .await;
                eprintln!("deezer-tui: daemon stopped");
            }
            Err(_) => {
                eprintln!("deezer-tui: no daemon running");
            }
        }
        Ok(())
    })
}

/// Fork: child becomes daemon, parent waits then launches as client.
#[cfg(unix)]
fn start_with_fork(show_updated: bool) -> Result<()> {
    match unsafe { libc::fork() } {
        -1 => {
            anyhow::bail!("fork() failed");
        }
        0 => {
            // === CHILD: become daemon ===
            unsafe { libc::setsid() };

            // Redirect stdin/stdout/stderr to /dev/null
            let devnull = std::fs::File::open("/dev/null")?;
            use std::os::unix::io::AsRawFd;
            unsafe {
                libc::dup2(devnull.as_raw_fd(), 0); // stdin
                libc::dup2(devnull.as_raw_fd(), 1); // stdout
                libc::dup2(devnull.as_raw_fd(), 2); // stderr
            }

            // Initialize daemon logging to its own file (after fork)
            init_logging("deezer-daemon.log");

            // Build tokio runtime AFTER fork (no inherited threads)
            let rt = build_daemon_runtime()?;
            rt.block_on(async {
                match daemon::Daemon::new() {
                    Ok(mut d) => {
                        if let Err(e) = d.run().await {
                            // Can't print, we redirected stderr — just exit
                            let _ = e;
                        }
                    }
                    Err(_) => {}
                }
            });

            // Clean exit
            std::process::exit(0);
        }
        _child_pid => {
            // === PARENT: wait for daemon socket, then run as client ===
            init_logging("deezer-tui.log");

            // Wait for the daemon to start listening (up to 3 seconds)
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if ipc::is_daemon_running() {
                    break;
                }
            }

            if !ipc::is_daemon_running() {
                anyhow::bail!("Daemon failed to start (socket not available)");
            }

            // Run as client
            let rt = build_client_runtime()?;
            rt.block_on(async {
                let mut client = client::Client::connect().await?;
                client.run(show_updated).await
            })
        }
    }
}

/// Spawn a detached background daemon process on Windows, wait for its Named
/// Pipe to become ready, then launch as the interactive TUI client.
#[cfg(windows)]
fn start_with_spawn(show_updated: bool) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command as ProcessCommand, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    init_logging("deezer-tui.log");

    let exe = std::env::current_exe()?;
    ProcessCommand::new(exe)
        .arg("--daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()?;

    // Wait for the daemon Named Pipe to start accepting connections (up to 3s)
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        if ipc::is_daemon_running() {
            break;
        }
    }

    if !ipc::is_daemon_running() {
        anyhow::bail!("Daemon failed to start (named pipe not available)");
    }

    let rt = build_client_runtime()?;
    rt.block_on(async {
        let mut client = client::Client::connect().await?;
        client.run(show_updated).await
    })
}

/// GUID and display name of the dedicated transparent Windows Terminal profile
/// created by the MSI fragment and `installer/setup-windows-terminal.ps1`.
#[cfg(windows)]
const DEEZER_WT_PROFILE_GUID: &str = "{d3e2e700-7010-4b88-9f1a-000000000001}";
#[cfg(windows)]
const DEEZER_WT_PROFILE_NAME: &str = "Deezer TUI";

#[cfg(windows)]
fn is_deezer_wt_profile_id(profile_id: &str) -> bool {
    profile_id.trim().eq_ignore_ascii_case(DEEZER_WT_PROFILE_GUID)
}

#[cfg(windows)]
fn find_wt_exe() -> Option<std::path::PathBuf> {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let candidate = std::path::PathBuf::from(local_app_data)
            .join("Microsoft")
            .join("WindowsApps")
            .join("wt.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("wt.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn settings_has_deezer_profile(path: &std::path::Path) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    let lower = content.to_ascii_lowercase();
    lower.contains(&DEEZER_WT_PROFILE_GUID.to_ascii_lowercase())
        || content.contains(&format!("\"{DEEZER_WT_PROFILE_NAME}\""))
}

/// Check whether the `"Deezer TUI"` profile is registered in Windows Terminal
/// (via MSI fragment or `settings.json`) so we never trigger a "profile not
/// found" dialog from `wt.exe`.
#[cfg(windows)]
fn has_deezer_wt_profile() -> bool {
    // 1. Machine-wide fragment installed by the MSI.
    if let Ok(program_data) = std::env::var("ProgramData") {
        let fragment = std::path::PathBuf::from(program_data)
            .join("Microsoft")
            .join("Windows Terminal")
            .join("Fragments")
            .join("DeezerTUI")
            .join("deezer-tui.json");
        if fragment.is_file() {
            return true;
        }
    }

    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let local = std::path::PathBuf::from(&local_app_data);

        // 2. Per-user fragment.
        let user_fragment = local
            .join("Microsoft")
            .join("Windows Terminal")
            .join("Fragments")
            .join("DeezerTUI")
            .join("deezer-tui.json");
        if user_fragment.is_file() {
            return true;
        }

        // 3. Packaged Windows Terminal settings.json (Stable / Preview).
        let packages_dir = local.join("Packages");
        if let Ok(entries) = fs::read_dir(packages_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name
                    .to_string_lossy()
                    .starts_with("Microsoft.WindowsTerminal")
                {
                    let settings = entry.path().join("LocalState").join("settings.json");
                    if settings_has_deezer_profile(&settings) {
                        return true;
                    }
                }
            }
        }

        // 4. Unpackaged Windows Terminal settings.json.
        let unpackaged = local
            .join("Microsoft")
            .join("Windows Terminal")
            .join("settings.json");
        if settings_has_deezer_profile(&unpackaged) {
            return true;
        }
    }

    false
}

/// On Windows, when `deezer-tui` is launched interactively from a regular
/// terminal (PowerShell, CMD, or another Windows Terminal profile), relaunch
/// inside Windows Terminal's dedicated transparent `"Deezer TUI"` profile so
/// Dark Glass + Acrylic transparency activates just like the Start Menu and
/// Desktop shortcuts.
///
/// Returns `true` if `wt.exe` was spawned and the current process should exit.
#[cfg(windows)]
fn maybe_relaunch_in_wt_profile(args: &[String], config: &deezer_core::Config) -> bool {
    use std::process::{Command as ProcessCommand, Stdio};

    if args.iter().any(|a| a == "--in-profile" || a == "--no-wt")
        || std::env::var_os("DEEZER_TUI_NO_WT").is_some()
        || std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_TTY").is_some()
    {
        return false;
    }

    if config.bg_transparency < 50 {
        return false;
    }

    if std::env::var("WT_PROFILE_ID")
        .is_ok_and(|id| is_deezer_wt_profile_id(&id))
    {
        return false;
    }

    let Some(wt_exe) = find_wt_exe() else {
        return false;
    };

    if !has_deezer_wt_profile() {
        return false;
    }

    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };

    let mut cmd = ProcessCommand::new(&wt_exe);
    cmd.args(["-p", DEEZER_WT_PROFILE_NAME, "--"])
        .arg(&current_exe)
        .arg("--in-profile");
    if args.iter().any(|a| a == "--updated") {
        cmd.arg("--updated");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    cmd.spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_time() {
        assert_eq!(format_time(0), "00:00");
        assert_eq!(format_time(9), "00:09");
        assert_eq!(format_time(59), "00:59");
        assert_eq!(format_time(60), "01:00");
        assert_eq!(format_time(65), "01:05");
        assert_eq!(format_time(3600), "60:00");
    }

    #[cfg(windows)]
    #[test]
    fn test_is_deezer_wt_profile_id() {
        assert!(is_deezer_wt_profile_id(
            "{d3e2e700-7010-4b88-9f1a-000000000001}"
        ));
        assert!(is_deezer_wt_profile_id(
            "{D3E2E700-7010-4B88-9F1A-000000000001}"
        ));
        assert!(!is_deezer_wt_profile_id(
            "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}"
        ));
    }
}
