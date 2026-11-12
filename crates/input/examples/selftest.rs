//! Bounded, automatic self-test for the keyboard hook.
//!
//! The test injects only F13..F24 keys. It never sends volume or media keys
//! and never changes the real system volume. Total runtime is well under ten
//! seconds, including failure paths.
//!
//! In sandboxed environments (for example a low-integrity token) Windows can
//! silently drop injected input before any low-level hook sees it. If the live
//! check fails, the test therefore runs a bare `WH_KEYBOARD_LL` hook probe; it
//! only reports `SKIPPED live injection` when that bare hook also cannot see an
//! injected F13. If the bare hook sees the key, the real hook is buggy and the
//! test fails.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use mixer_input::{Bindings, KeyCombo, KeyEvent, KeyboardHook};
use windows::Win32::Foundation::{
    GetLastError, SetLastError, HINSTANCE, LPARAM, LRESULT, WIN32_ERROR, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_F13, VK_F16, VK_F20,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT,
};

const EVENT_TIMEOUT: Duration = Duration::from_secs(2);
const QUIET_TIMEOUT: Duration = Duration::from_millis(500);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Why the live check could not complete.
enum LiveFailure {
    /// Starting or configuring the hook failed; this is a bug, not an
    /// environment limitation.
    Setup(String),
    /// The hook was running but no expected event arrived.
    Observe(String),
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_key(vk: VIRTUAL_KEY, key_up: bool) -> Result<(), String> {
    let input = key_input(vk, key_up);
    // SAFETY: clears the thread's last error so the value read below belongs to
    // SendInput.
    unsafe { SetLastError(WIN32_ERROR(0)) };
    // SAFETY: `input` is a fully initialized keyboard INPUT and the passed
    // size is the size of that structure, as required by SendInput.
    let inserted = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    // SAFETY: reads the thread's last error, set by SendInput if it failed.
    let last_error = unsafe { GetLastError() };
    if inserted != 1 {
        return Err(format!(
            "SendInput inserted {inserted} event(s) for vk 0x{:02X} (key_up={key_up}), GetLastError={}",
            vk.0, last_error.0
        ));
    }
    Ok(())
}

fn tap_key(vk: VIRTUAL_KEY) -> Result<(), String> {
    send_key(vk, false)?;
    send_key(vk, true)
}

fn expect_event(
    receiver: &Receiver<KeyEvent>,
    expected: &KeyEvent,
    label: &str,
) -> Result<(), String> {
    match receiver.recv_timeout(EVENT_TIMEOUT) {
        Ok(event) if &event == expected => {
            println!("PASS: {label} (received {event:?})");
            Ok(())
        }
        Ok(event) => Err(format!("{label}: expected {expected:?}, got {event:?}")),
        Err(RecvTimeoutError::Timeout) => {
            Err(format!("{label}: timed out waiting for {expected:?}"))
        }
        Err(RecvTimeoutError::Disconnected) => {
            Err(format!("{label}: hook event channel disconnected"))
        }
    }
}

fn expect_quiet(receiver: &Receiver<KeyEvent>, label: &str) -> Result<(), String> {
    match receiver.recv_timeout(QUIET_TIMEOUT) {
        Err(RecvTimeoutError::Timeout) => {
            println!("PASS: {label} (no event within {QUIET_TIMEOUT:?})");
            Ok(())
        }
        Ok(event) => Err(format!("{label}: unexpectedly received {event:?}")),
        Err(RecvTimeoutError::Disconnected) => {
            Err(format!("{label}: hook event channel disconnected"))
        }
    }
}

fn live_test() -> Result<(), LiveFailure> {
    let bindings = Bindings {
        raise: Some(KeyCombo::parse("F13").ok_or_else(|| {
            LiveFailure::Setup("F13 should parse as a key combination".to_owned())
        })?),
        lower: Some(KeyCombo::parse("F14").ok_or_else(|| {
            LiveFailure::Setup("F14 should parse as a key combination".to_owned())
        })?),
        mute: Some(KeyCombo::parse("F15").ok_or_else(|| {
            LiveFailure::Setup("F15 should parse as a key combination".to_owned())
        })?),
        group_keys: vec![(
            7,
            KeyCombo::parse("Ctrl+F16").ok_or_else(|| {
                LiveFailure::Setup("Ctrl+F16 should parse as a key combination".to_owned())
            })?,
        )],
    };

    let (hook, receiver) = KeyboardHook::start(bindings)
        .map_err(|error| LiveFailure::Setup(format!("hook start: {error}")))?;
    println!("PASS: hook started");

    hook.set_ignore_injected(false);
    hook.set_swallow_volume_keys(true);
    println!("PASS: configured to observe injected keys and swallow volume keys");

    tap_key(VK_F13).map_err(LiveFailure::Observe)?;
    expect_event(&receiver, &KeyEvent::Raise, "F13 raises").map_err(LiveFailure::Observe)?;

    send_key(VK_CONTROL, false).map_err(LiveFailure::Observe)?;
    thread::sleep(Duration::from_millis(50));
    let group_result = tap_key(VK_F16).and_then(|()| {
        expect_event(
            &receiver,
            &KeyEvent::SelectGroup(7),
            "Ctrl+F16 selects group 7",
        )
    });
    let control_up = send_key(VK_CONTROL, true);
    group_result.map_err(LiveFailure::Observe)?;
    control_up.map_err(LiveFailure::Observe)?;

    hook.set_swallow_volume_keys(false);
    tap_key(VK_F13).map_err(LiveFailure::Observe)?;
    expect_quiet(
        &receiver,
        "F13 is neither swallowed nor reported when swallowing is off",
    )
    .map_err(LiveFailure::Observe)?;

    hook.begin_capture();
    tap_key(VK_F20).map_err(LiveFailure::Observe)?;
    let captured = KeyEvent::Captured(KeyCombo {
        vk: 0x83,
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    });
    expect_event(&receiver, &captured, "F20 is captured").map_err(LiveFailure::Observe)?;

    println!("PASS: selftest complete");
    Ok(())
}

/// Counts injected F13 key-downs seen by the bare probe hook.
static PROBE_F13_DOWNS: AtomicU32 = AtomicU32::new(0);

/// Bare `WH_KEYBOARD_LL` procedure used only by [`minimal_hook_sees_injected_f13`].
///
/// The probe deliberately contains no binding, capture or swallow logic: it
/// only counts F13 key-downs and passes every event on.
unsafe extern "system" fn probe_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_KEYDOWN {
        // SAFETY: For WH_KEYBOARD_LL, lparam points to a KBDLLHOOKSTRUCT.
        let keyboard = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if keyboard.vkCode == u32::from(VK_F13.0) {
            PROBE_F13_DOWNS.fetch_add(1, Ordering::Relaxed);
        }
    }
    // SAFETY: passes the arguments Windows supplied through unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Runs a minimal standalone low-level hook and checks whether injected F13
/// reaches it at all in this environment.
///
/// Returns `Ok(false)` when the hook installed successfully, `SendInput`
/// succeeded, and no callback arrived; that proves the environment filters
/// injected input before it reaches any low-level hook.
fn minimal_hook_sees_injected_f13() -> Result<bool, String> {
    PROBE_F13_DOWNS.store(0, Ordering::Relaxed);
    let (ready_sender, ready_receiver) = mpsc::channel::<Result<u32, String>>();

    let thread = thread::Builder::new()
        .name("minimal-hook-probe".to_owned())
        .spawn(move || {
            // SAFETY: the module handle belongs to this executable and keeps
            // the hook procedure mapped.
            let module = unsafe { GetModuleHandleW(None) }
                .ok()
                .map(|module| HINSTANCE(module.0));
            // SAFETY: `probe_proc` is a valid `extern "system"` procedure in
            // this process.
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(probe_proc), module, 0) } {
                Ok(hook) => {
                    let mut message = MSG::default();
                    // SAFETY: creates this thread's message queue before the
                    // caller starts injecting.
                    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
                    // SAFETY: no preconditions.
                    let thread_id = unsafe { GetCurrentThreadId() };
                    let _ = ready_sender.send(Ok(thread_id));
                    loop {
                        // SAFETY: `message` is a valid, writable MSG.
                        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
                        if result.0 <= 0 {
                            break;
                        }
                    }
                    // SAFETY: `hook` was installed above and is not unhooked.
                    let _ = unsafe { UnhookWindowsHookEx(hook) };
                }
                Err(error) => {
                    let _ = ready_sender.send(Err(format!("minimal hook install: {error:?}")));
                }
            }
        })
        .map_err(|error| format!("minimal probe thread: {error}"))?;

    let thread_id = match ready_receiver.recv_timeout(PROBE_TIMEOUT) {
        Ok(Ok(thread_id)) => thread_id,
        Ok(Err(error)) => {
            let _ = thread.join();
            return Err(error);
        }
        Err(error) => return Err(format!("minimal hook did not report installation: {error}")),
    };

    let mut injection_result = Ok(());
    for _ in 0..3 {
        if let Err(error) = tap_key(VK_F13) {
            injection_result = Err(error);
            break;
        }
        thread::sleep(Duration::from_millis(120));
        if PROBE_F13_DOWNS.load(Ordering::Relaxed) > 0 {
            break;
        }
    }
    let seen = PROBE_F13_DOWNS.load(Ordering::Relaxed) > 0;
    println!(
        "DIAGNOSTIC: bare WH_KEYBOARD_LL hook saw {} injected F13 key-down(s)",
        PROBE_F13_DOWNS.load(Ordering::Relaxed)
    );

    // SAFETY: posts WM_QUIT to the probe thread so it leaves its message loop.
    let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    let _ = thread.join();

    match injection_result {
        Ok(()) => Ok(seen),
        Err(error) => Err(error),
    }
}

fn main() {
    match live_test() {
        Ok(()) => println!("SELFTEST PASS"),
        Err(LiveFailure::Setup(error)) => {
            eprintln!("SELFTEST FAILED: {error}");
            std::process::exit(1);
        }
        Err(LiveFailure::Observe(error)) => {
            eprintln!("live injection check failed: {error}");
            match minimal_hook_sees_injected_f13() {
                Ok(false) => {
                    println!(
                        "SKIPPED live injection: a bare WH_KEYBOARD_LL hook also received no injected F13 ({error})"
                    );
                    println!("SELFTEST SKIPPED: live check needs real hardware");
                }
                Ok(true) => {
                    eprintln!(
                        "SELFTEST FAILED: a bare WH_KEYBOARD_LL hook did receive injected F13, so the mixer-input hook is buggy"
                    );
                    std::process::exit(1);
                }
                Err(probe_error) => {
                    eprintln!(
                        "SELFTEST FAILED: the minimal hook probe could not run: {probe_error}"
                    );
                    std::process::exit(1);
                }
            }
        }
    }
}
