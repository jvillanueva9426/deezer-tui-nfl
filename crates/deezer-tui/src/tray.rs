//! Native Windows system tray icon ("hidden icons" notification area) managed
//! by the background daemon.
//!
//! When the user closes the terminal window (`X`) or detaches (`Ctrl+C` /
//! `Ctrl+Z` / Settings → Background), the daemon keeps playing in the
//! background and places a Deezer TUI icon in the Windows notification area so
//! the user can reopen the terminal UI with a click or shut the player down
//! completely from the context menu.
//!
//! When the user opens the TUI again (by clicking the tray icon or running
//! `deezer-tui`), the tray icon hides; when the user quits inside `deezer-tui`
//! (`Ctrl+Q`, Settings → Quit, or `deezer-tui -q`), the daemon stops playback,
//! removes the tray icon, and exits completely.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, LoadIconW, LoadImageW,
    PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow,
    SetMenuDefaultItem, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT,
    GWLP_USERDATA, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, MF_SEPARATOR,
    MF_STRING, MSG, SW_SHOWNORMAL, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP,
    WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW,
    WS_OVERLAPPED,
};

use crate::i18n::t;
use crate::protocol::Command;

const TRAY_ICON_ID: u32 = 1;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_SYNC: u32 = WM_APP + 2;
const WM_TRAY_SHUTDOWN: u32 = WM_APP + 3;

const MENU_OPEN: usize = 1001;
const MENU_TOGGLE_PAUSE: usize = 1002;
const MENU_NEXT: usize = 1003;
const MENU_PREV: usize = 1004;
const MENU_QUIT: usize = 1005;

/// Minimum delay between two tray-triggered terminal launches so a double-click
/// (which fires both `WM_LBUTTONUP` and `WM_LBUTTONDBLCLK`) never opens two
/// terminal windows.
const REOPEN_DEBOUNCE: Duration = Duration::from_millis(800);

#[derive(Debug, Clone)]
struct SharedTrayState {
    visible: bool,
    tooltip: String,
    is_playing: bool,
}

impl Default for SharedTrayState {
    fn default() -> Self {
        Self {
            visible: false,
            tooltip: "Deezer TUI".to_string(),
            is_playing: false,
        }
    }
}

/// Handle held by the daemon to control the Windows system tray thread.
pub struct TrayHandle {
    state: Arc<Mutex<SharedTrayState>>,
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl TrayHandle {
    /// Start the hidden Win32 tray window thread. Initially hidden until the
    /// interactive TUI window closes or detaches to the background.
    pub fn spawn(cmd_tx: UnboundedSender<Command>) -> Option<Self> {
        let state = Arc::new(Mutex::new(SharedTrayState::default()));
        let state_for_thread = Arc::clone(&state);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Option<isize>>(1);

        let thread = thread::Builder::new()
            .name("deezer-tray".into())
            .spawn(move || run_tray_loop(state_for_thread, cmd_tx, ready_tx))
            .ok()?;

        match ready_rx.recv() {
            Ok(Some(hwnd)) => Some(Self {
                state,
                hwnd,
                thread: Some(thread),
            }),
            _ => {
                let _ = thread.join();
                None
            }
        }
    }

    /// Show or hide the Deezer TUI icon in the Windows notification area.
    pub fn set_visible(&self, visible: bool) {
        let changed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.visible == visible {
                false
            } else {
                st.visible = visible;
                true
            }
        };
        if changed {
            self.post(WM_TRAY_SYNC);
        }
    }

    /// Update the hover tooltip and play/pause menu label.
    pub fn update_status(&self, tooltip: String, is_playing: bool) {
        let should_sync = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.tooltip == tooltip && st.is_playing == is_playing {
                false
            } else {
                st.tooltip = tooltip;
                st.is_playing = is_playing;
                st.visible
            }
        };
        if should_sync {
            self.post(WM_TRAY_SYNC);
        }
    }

    /// Remove the tray icon (if shown) and exit the Win32 message thread.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.thread.take() {
            self.post(WM_TRAY_SHUTDOWN);
            let _ = handle.join();
        }
    }

    fn post(&self, msg: u32) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd as *mut core::ffi::c_void),
                    msg,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WindowCtx {
    state: Arc<Mutex<SharedTrayState>>,
    cmd_tx: UnboundedSender<Command>,
    icon: HICON,
    icon_added: std::cell::Cell<bool>,
    taskbar_created_msg: u32,
    last_reopen: std::cell::Cell<Option<Instant>>,
}

fn run_tray_loop(
    state: Arc<Mutex<SharedTrayState>>,
    cmd_tx: UnboundedSender<Command>,
    ready_tx: std::sync::mpsc::SyncSender<Option<isize>>,
) {
    unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(None);
            return;
        };

        let class_name = w!("DeezerTuiTrayWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        // Ignore already-registered error if another instance registered it earlier.
        let _ = RegisterClassExW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            class_name,
            w!("Deezer TUI"),
            WS_OVERLAPPED,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            hinstance,
            None,
        ) else {
            let _ = ready_tx.send(None);
            return;
        };

        let icon = load_tray_icon(hinstance);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        let ctx = Box::new(WindowCtx {
            state,
            cmd_tx,
            icon,
            icon_added: std::cell::Cell::new(false),
            taskbar_created_msg,
            last_reopen: std::cell::Cell::new(None),
        });
        let ctx_ptr = Box::into_raw(ctx);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);

        let _ = ready_tx.send(Some(hwnd.0 as isize));

        let mut msg = MSG::default();
        // `GetMessageW` returns > 0 for messages, 0 for WM_QUIT, and -1 on error.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Ensure the icon is removed and free WindowCtx cleanly.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let ctx = Box::from_raw(ctx_ptr);
        remove_tray_icon(hwnd, &ctx);
    }
}

unsafe fn load_tray_icon(hinstance: windows::Win32::Foundation::HMODULE) -> HICON {
    // Resource ID 1 is embedded by `build.rs` from `deezer-tui.rc` (`installer/deezer-tui.ico`).
    if let Ok(handle) = LoadImageW(
        hinstance,
        PCWSTR(1usize as *const u16),
        IMAGE_ICON,
        0,
        0,
        LR_DEFAULTSIZE | LR_SHARED,
    ) {
        if !handle.is_invalid() {
            return HICON(handle.0);
        }
    }
    LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Never unwind across the Win32 `extern "system"` FFI boundary.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let ctx_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowCtx;
        if ctx_ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        // Shared reference only: TrackPopupMenu runs a nested modal message loop
        // that can re-enter `tray_wnd_proc` on the same thread, so `&mut` here
        // would be Undefined Behavior due to aliasing.
        let ctx = &*ctx_ptr;

        if msg == WM_TRAY_SYNC {
            sync_tray_icon(hwnd, ctx);
            return LRESULT(0);
        }

        if msg == WM_TRAY_SHUTDOWN {
            remove_tray_icon(hwnd, ctx);
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }

        if ctx.taskbar_created_msg != 0 && msg == ctx.taskbar_created_msg {
            // Explorer restarted: re-register the icon if it should be visible.
            ctx.icon_added.set(false);
            sync_tray_icon(hwnd, ctx);
            return LRESULT(0);
        }

        if msg == WM_TRAY_CALLBACK {
            let event = (lparam.0 as u32) & 0xFFFF;
            match event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    reopen_tui_window(ctx);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    show_context_menu(hwnd, ctx);
                }
                _ => {}
            }
            return LRESULT(0);
        }

        if msg == WM_DESTROY {
            remove_tray_icon(hwnd, ctx);
            PostQuitMessage(0);
            return LRESULT(0);
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| LRESULT(0))
}

unsafe fn sync_tray_icon(hwnd: HWND, ctx: &WindowCtx) {
    let snapshot = ctx.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !snapshot.visible {
        remove_tray_icon(hwnd, ctx);
        return;
    }

    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: ctx.icon,
        ..Default::default()
    };
    copy_tooltip_wide(&snapshot.tooltip, &mut nid.szTip);

    if !ctx.icon_added.get() {
        if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            ctx.icon_added.set(true);
            debug!("Windows tray icon shown");
        } else {
            warn!("Shell_NotifyIconW(NIM_ADD) failed");
        }
    } else {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

unsafe fn remove_tray_icon(hwnd: HWND, ctx: &WindowCtx) {
    if !ctx.icon_added.get() {
        return;
    }
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    ctx.icon_added.set(false);
    debug!("Windows tray icon hidden");
}

unsafe fn show_context_menu(hwnd: HWND, ctx: &WindowCtx) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };

    let s = t();
    let is_playing = ctx.state.lock().unwrap_or_else(|e| e.into_inner()).is_playing;
    let toggle_label = if is_playing { s.tray_pause } else { s.tray_play };

    let open_w = encode_wide_null(s.tray_open);
    let toggle_w = encode_wide_null(toggle_label);
    let next_w = encode_wide_null(s.tray_next);
    let prev_w = encode_wide_null(s.tray_prev);
    let quit_w = encode_wide_null(s.tray_quit);

    let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, PCWSTR(open_w.as_ptr()));
    let _ = SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_PAUSE, PCWSTR(toggle_w.as_ptr()));
    let _ = AppendMenuW(menu, MF_STRING, MENU_NEXT, PCWSTR(next_w.as_ptr()));
    let _ = AppendMenuW(menu, MF_STRING, MENU_PREV, PCWSTR(prev_w.as_ptr()));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, PCWSTR(quit_w.as_ptr()));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    // Required by Win32 so clicking outside the popup menu dismisses it cleanly.
    let _ = SetForegroundWindow(hwnd);
    let selected = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);

    match selected.0 as usize {
        MENU_OPEN => reopen_tui_window(ctx),
        MENU_TOGGLE_PAUSE => {
            let _ = ctx.cmd_tx.send(Command::TogglePause);
        }
        MENU_NEXT => {
            let _ = ctx.cmd_tx.send(Command::NextTrack);
        }
        MENU_PREV => {
            let _ = ctx.cmd_tx.send(Command::PrevTrack);
        }
        MENU_QUIT => {
            let _ = ctx.cmd_tx.send(Command::Shutdown);
        }
        _ => {}
    }
}

/// Launch a fresh interactive terminal running `deezer-tui.exe` so the user
/// returns to their live player session. Prefers the dedicated transparent
/// Windows Terminal profile ("Deezer TUI") when `wt.exe` is installed.
fn reopen_tui_window(ctx: &WindowCtx) {
    if ctx
        .last_reopen
        .get()
        .is_some_and(|t| t.elapsed() < REOPEN_DEBOUNCE)
    {
        return;
    }
    ctx.last_reopen.set(Some(Instant::now()));

    // Prefer launching through Windows Terminal's dedicated transparent profile
    // so reopening from the system tray keeps the Dark Glass / acrylic look.
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let wt_exe = std::path::PathBuf::from(local_app_data)
            .join("Microsoft")
            .join("WindowsApps")
            .join("wt.exe");
        if wt_exe.exists() {
            let wt_wide = encode_os_wide_null(wt_exe.as_os_str());
            let args_wide = encode_wide_null(r#"-p "Deezer TUI""#);
            let result = unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(wt_wide.as_ptr()),
                    PCWSTR(args_wide.as_ptr()),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            if (result.0 as isize) > 32 {
                info!("Reopened Deezer TUI in Windows Terminal profile from system tray");
                return;
            }
            warn!(
                code = result.0 as isize,
                "ShellExecuteW failed to launch wt.exe; falling back to direct executable"
            );
        }
    }

    let Ok(exe) = std::env::current_exe() else {
        warn!("Cannot determine current_exe to reopen Deezer TUI");
        return;
    };

    let exe_wide = encode_os_wide_null(exe.as_os_str());
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        warn!(code = result.0 as isize, "ShellExecuteW failed to reopen Deezer TUI");
    } else {
        info!("Reopened Deezer TUI terminal from system tray");
    }
}

fn encode_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn encode_os_wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Copy `text` into a fixed-size UTF-16 `szTip` buffer, always null-terminated
/// and never splitting a UTF-16 surrogate pair.
fn copy_tooltip_wide(text: &str, dest: &mut [u16]) {
    dest.fill(0);
    if dest.len() <= 1 {
        return;
    }
    let max_units = dest.len() - 1;
    let mut written = 0usize;
    for ch in text.chars() {
        let needed = ch.len_utf16();
        if written + needed > max_units {
            break;
        }
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        dest[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    }
    dest[written] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_copy_null_terminates_and_preserves_unicode() {
        let mut buf = [0u16; 128];
        copy_tooltip_wide("Deezer TUI — ▶ Canción de prueba", &mut buf);
        let nul = buf.iter().position(|&c| c == 0).unwrap();
        let decoded = String::from_utf16(&buf[..nul]).unwrap();
        assert_eq!(decoded, "Deezer TUI — ▶ Canción de prueba");
    }

    #[test]
    fn tooltip_copy_never_splits_surrogate_pair() {
        // 🎵 takes 2 UTF-16 code units; with buffer len 3 (max 2 units + NUL),
        // "a🎵" needs 3 units so only "a" should fit cleanly.
        let mut buf = [0u16; 3];
        copy_tooltip_wide("a🎵", &mut buf);
        let nul = buf.iter().position(|&c| c == 0).unwrap();
        let decoded = String::from_utf16(&buf[..nul]).unwrap();
        assert_eq!(decoded, "a");
    }
}
