# Deezer TUI for Windows

[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11%20(x64)%20%7C%20Linux%20%7C%20macOS-0078D6.svg?logo=windows)](https://github.com/jvillanueva9426/deezer-tui)
[![Rust](https://img.shields.io/badge/Rust-1.90%2B-orange.svg?logo=rust)](https://www.rust-lang.org/)
[![Built With Ratatui](https://ratatui.rs/built-with-ratatui/badge.svg)](https://ratatui.rs/)
[![Installer](https://img.shields.io/badge/Installer-.MSI%20(WiX)-blueviolet.svg)](https://github.com/jvillanueva9426/deezer-tui/releases)
[![Upstream](https://img.shields.io/badge/Fork%20of-Tatayoyoh%2Fdeezer--tui-lightgrey.svg?logo=github)](https://github.com/Tatayoyoh/deezer-tui)

<div align="center">
    <img src="assets/logo.png" alt="Deezer TUI logo"/>
    <br>
    <h3>Native Windows port of Deezer TUI — written 100% in Rust (no WSL2 required)</h3>
    <p><em>Tired of using 300 MB of RAM just to play music on Windows?</em></p>
    <div align="center">
        Native Windows 10 / 11 executable &amp; <code>.msi</code> installer<br>
        Ultra-low memory footprint (~5–8 MB RAM) &amp; zero external players (native WASAPI audio)<br>
        Background playback daemon via Windows Named Pipes (<code>Ctrl+Z</code> / <code>Ctrl+C</code>)<br>
        Easy browser login through <code>deezer.com</code> &amp; full Deezer feature support<br>
    </div>
</div>

---

> **About this fork:** This is a native **Windows port** of [Tatayoyoh/deezer-tui](https://github.com/Tatayoyoh/deezer-tui) (which originally supported Linux, macOS, and WSL2 only). It keeps full Linux/macOS compatibility while bringing first-class native Windows support — including a classic `.msi` Windows installer with Start Menu & Desktop shortcuts, custom icon, and `PATH` integration.

## Install on Windows

### Option 1: Windows Installer (`.msi`) — Recommended
1. Download `deezer-tui-1.22.0-x64.msi` from the [Releases](https://github.com/jvillanueva9426/deezer-tui/releases) page.
2. Double-click the `.msi` and follow the installer wizard.
3. Launch **Deezer TUI** from the **Start Menu**, **Desktop shortcut**, or by running `deezer-tui` in **Windows Terminal** / **PowerShell**.

The `.msi` installer automatically configures:
- Installation under `C:\Program Files\Deezer TUI\`
- Start Menu (`Programs → Deezer TUI`) and Desktop shortcuts with a custom icon
- System `PATH` registration so `deezer-tui` works from any terminal
- Standard entry in Windows *Installed Apps / Add or Remove Programs* for clean uninstallation and upgrades

### Option 2: Portable Binary (`.exe`)
Download or build `deezer-tui.exe` and run it directly in **Windows Terminal** or **PowerShell**:
```powershell
.\deezer-tui.exe
```

> **Tip:** [Windows Terminal](https://apps.microsoft.com/detail/9n0dx20hk701) (built into Windows 11) is recommended for the best colors, Unicode icons, and mouse support.

### Linux / macOS
Linux and macOS compatibility is fully preserved. See [Tatayoyoh/deezer-tui](https://github.com/Tatayoyoh/deezer-tui) or build from source with `cargo build --release`.

## What's Added for Windows

- **Native Windows Named Pipes IPC (`\\.\pipe\deezer-tui-*`)**: replaces Unix domain sockets for client/daemon and CLI communication, with remote clients rejected.
- **Detached Background Daemon**: spawns cleanly in the background (`CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`) so music keeps playing even after detaching (`Ctrl+Z` / `Ctrl+C`) or closing the terminal window.
- **Native WASAPI Audio Output**: built-in playback via `rodio` / `cpal` and pure-Rust MP3/FLAC decoding via `symphonia` — no `mpv`, `vlc`, `ffmpeg`, or WSL2 needed.
- **Windows Streaming Cache**: anonymous cache files backed by `FILE_FLAG_DELETE_ON_CLOSE` and positional `seek_read`/`seek_write` I/O.
- **One-Click Browser Login**: opens your default Windows browser (`rundll32`) and registers a temporary per-user `deezer://` protocol handler in `HKCU\Software\Classes\deezer` (no admin rights needed, cleanly restored afterward), plus `Ctrl+V` paste fallback.
- **Automatic Windows Language Detection**: detects your Windows locale via `GetUserDefaultLocaleName`.
- **PowerShell Completions**: generate native tab completions with `deezer-tui --completions powershell`.
- **Safe Windows Self-Update**: supports replacing a running `.exe` via `.exe.old` staging.
- **Native `.msi` Installer & Embedded Icon**: custom multi-resolution `.ico` and Windows `VS_VERSION_INFO` metadata embedded directly into `deezer-tui.exe`.

## Features

- ✅ Native Windows 10/11 support (no WSL2) + Linux & macOS
- ✅ Login through `deezer.com` (browser OAuth or ARL token)
- ✅ Deezer Family profiles
- ✅ Rich [keyboard shortcuts](#useful-shortcuts) & mouse support
- ✅ Background music player daemon (detach and control from CLI)
- ✅ Official Deezer dark themes & background transparency
- ✅ Audio quality selection (MP3 64/128/320, FLAC)
- ✅ Multi-language interface (English, Español, Français, Português, Deutsch)
- ✅ Offline mode with downloaded tracks
- ✅ Album/Artist cover art previews
- ✅ CLI controls & JSON status output (`--status`, `--json`, `--volume`, `--toggle`, `--next`, `--prev`, `--quit`, etc.)
- ✅ Shell completions for PowerShell, Bash, Zsh, and Fish (`--completions <shell>`)
- ✅ Dynamic terminal window/tab title
- ✅ 10-band biquad Equalizer
- ✅ HTTP and SOCKS5 proxies (`HTTPS_PROXY`, `ALL_PROXY`)

## CLI Controls (PowerShell / Windows Terminal)

While music is playing in the background, you can control the daemon from any terminal or script:

```powershell
deezer-tui --status          # Show current track and playback progress
deezer-tui --status --json   # JSON status output for scripts/widgets
deezer-tui --toggle          # Play / Pause (-p)
deezer-tui --next            # Next track (-n)
deezer-tui --prev            # Previous track (-b)
deezer-tui --volume 75       # Set volume (0-100)
deezer-tui --quit            # Stop the background daemon (-q)
```

Enable PowerShell tab completions by adding this to your `$PROFILE`:
```powershell
deezer-tui --completions powershell | Out-String | Invoke-Expression
```

## Useful Shortcuts

* Show shortcut list [`?`]
* Settings [`ctrl+o`] or `escape` on main window
* Background mode / detach [`ctrl+z`] or [`ctrl+c`]
* Deezer Flow [`f`]
* Mix inspired by the focused or playing track [`m`]
* Like focused element [`l`] / Like playing track [`L`]
* Like album/artist on its own page [`ctrl+l`]
* Context menu for focused element [`x`] / playing track [`ctrl+space`]
* Equalizer [`e`]
* Focused track's album page [`a`] / artist page [`t`]
* Waiting list / Queue [`w`]
* Seek forward / backward [`ctrl+→`] / [`ctrl+←`]

## In Action

Simple search
![search](assets/search.gif)

Theme selection
![themes](assets/themes.gif)

## Build from Source on Windows

### Prerequisites
- [Rust](https://rustup.rs/) (`1.90+`, `x86_64-pc-windows-msvc` toolchain)
- [Visual Studio C++ Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) (with Windows SDK for `link.exe` and `rc.exe`)
- Optional, for `.msi` packaging: [WiX Toolset v3.14](https://github.com/wixtoolset/wix3/releases)

### Build the Executable
```powershell
git clone https://github.com/jvillanueva9426/deezer-tui.git
cd deezer-tui
cargo build --release
```
The compiled executable (with embedded icon and version metadata) is created at `target\release\deezer-tui.exe`.

### Build the `.msi` Installer
```powershell
cd installer
candle -arch x64 "-dExePath=..\target\release\deezer-tui.exe" -out deezer-tui.wixobj deezer-tui.wxs
light -ext WixUIExtension -cultures:es-es -out deezer-tui-1.22.0-x64.msi deezer-tui.wixobj
```

### Run Tests
```powershell
cargo test
```

Additional developer documentation: [docs/TESTING.md](docs/TESTING.md) and [docs/PACKAGING.md](docs/PACKAGING.md).

## Contributors & Credits

- **[Tatayoyoh](https://github.com/Tatayoyoh/deezer-tui)** — Original creator of Deezer TUI (licensed under WTFPL).
- **[jvillanueva9426](https://github.com/jvillanueva9426)** — Windows fork maintainer & release packaging.
- **Google Gemini** — AI assistant for the native Windows port (Named Pipes IPC, detached daemon, Windows streaming I/O, web login handler, PowerShell completions, and WiX `.msi` installer).
