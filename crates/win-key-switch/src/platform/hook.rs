use key_switch_core::{Decision, Edge, Engine, Key, Mode};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const TOGGLE: u32 = WM_APP + 10;
pub const EMERGENCY: u32 = WM_APP + 11;
pub const INSPECT: u32 = WM_APP + 12;
pub const RIGHT: u32 = WM_APP + 13;
pub const SESSION_RESET: u32 = WM_APP + 14;
pub const QUIT: u32 = WM_APP + 15;
const RECOVER_FAULT: u32 = WM_APP + 16;

// A per-process tag prevents reprocessing our SendInput events; foreign
// injected events (including remote clients) are deliberately not excluded.
const TAG_PREFIX: usize = 0x574B_0000;

#[derive(Default)]
pub struct Shared {
    pub mode: AtomicU8,
    pub owned: AtomicU8,
    pub right: AtomicBool,
    pub inspecting: AtomicBool,
    pub installed: AtomicBool,
    pub events: AtomicU64,
    pub modifiers: AtomicU64,
    pub injected: AtomicU64,
    pub failures: AtomicU64,
    pub last: AtomicU64,
    pub notice: AtomicU32,
    pub quit_ready: AtomicBool,
    pub stopped: AtomicBool,
}

pub struct Worker {
    pub id: u32,
    pub shared: Arc<Shared>,
}

impl Worker {
    pub fn command(&self, message: u32) -> bool {
        unsafe { PostThreadMessageW(self.id, message, 0, 0) != 0 }
    }
}

struct Runtime {
    engine: Engine,
    hook: HHOOK,
    tag: usize,
    shared: Arc<Shared>,
    inspecting: bool,
}

thread_local! {
    static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

impl Runtime {
    fn publish(&self) {
        self.shared.mode.store(self.engine.mode() as u8, Relaxed);
        self.shared.owned.store(self.engine.owned_mask(), Relaxed);
        self.shared.right.store(self.engine.right_enabled(), Relaxed);
        self.shared.injected.store(self.engine.injected(), Relaxed);
        self.shared.failures.store(self.engine.failures(), Relaxed);
        self.shared.inspecting.store(self.inspecting, Relaxed);
    }

    fn install(&mut self) -> bool {
        if !self.hook.is_null() {
            return true;
        }
        self.hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(callback),
                GetModuleHandleW(std::ptr::null()),
                0,
            )
        };
        let ok = !self.hook.is_null();
        self.shared.installed.store(ok, Relaxed);
        if !ok {
            self.shared.notice.store(2, Relaxed);
        }
        ok
    }

    fn uninstall_if_idle(&mut self) {
        if self.engine.mode() == Mode::Disabled
            && !self.engine.has_pending()
            && !self.inspecting
            && !self.hook.is_null()
        {
            if unsafe { UnhookWindowsHookEx(self.hook) } != 0 {
                self.hook = null_mut();
                self.shared.installed.store(false, Relaxed);
            } else {
                self.shared.notice.store(5, Relaxed);
            }
        }
    }

    fn emergency(&mut self, reset: bool) -> bool {
        let tag = self.tag;
        let ok = self.engine.emergency(|key, edge| inject(key, edge, tag));
        if ok && reset {
            self.engine.reset_sources();
        }
        self.shared.notice.store(if ok { 0 } else { 3 }, Relaxed);
        self.publish();
        self.uninstall_if_idle();
        ok
    }

    fn command(&mut self, message: u32) -> bool {
        match message {
            TOGGLE => match self.engine.mode() {
                Mode::Enabled => self.engine.request_stop(),
                Mode::Draining => {}
                Mode::Fault => {
                    self.shared.notice.store(3, Relaxed);
                }
                Mode::Disabled => {
                    if self.install() {
                        // GetAsyncKeyState must not be used inside a LL callback.
                        let clear = Key::ALL
                            .iter()
                            .all(|k| unsafe { GetAsyncKeyState(vk(*k) as i32) } >= 0);
                        let ok = self.engine.enable(clear);
                        self.shared.notice.store(if ok { 0 } else { 1 }, Relaxed);
                    }
                }
            },
            EMERGENCY => {
                self.emergency(true);
            }
            SESSION_RESET => {
                self.inspecting = false;
                self.shared.last.store(0, Relaxed);
                self.emergency(true);
            }
            RECOVER_FAULT => {
                // Attempt cleanup without erasing the failure indication.
                let tag = self.tag;
                self.engine.emergency(|key, edge| inject(key, edge, tag));
                self.shared.notice.store(3, Relaxed);
            }
            INSPECT => {
                if self.inspecting {
                    self.inspecting = false;
                    self.shared.last.store(0, Relaxed);
                } else if self.install() {
                    self.inspecting = true;
                    self.shared.last.store(0, Relaxed);
                    self.shared.events.store(0, Relaxed);
                    self.shared.modifiers.store(0, Relaxed);
                }
            }
            RIGHT => {
                let next = !self.engine.right_enabled();
                if !self.engine.set_right(next) {
                    self.shared.notice.store(1, Relaxed);
                }
            }
            QUIT => {
                self.inspecting = false;
                if self.emergency(true) {
                    if self.hook.is_null() {
                        self.shared.quit_ready.store(true, Relaxed);
                        return false;
                    }
                }
                self.shared.notice.store(3, Relaxed);
            }
            _ => {}
        }
        self.publish();
        self.uninstall_if_idle();
        true
    }

    fn event(&mut self, event: &KBDLLHOOKSTRUCT, edge: Edge) -> Decision {
        if self.inspecting || self.engine.mode() != Mode::Disabled {
            self.shared.events.fetch_add(1, Relaxed);
        }
        let key = from_vk(event.vkCode);
        let modifier = key.is_some() || matches!(event.vkCode, 0xA0..=0xA3 | 0x10..=0x12);
        if self.inspecting && modifier {
            self.shared.modifiers.fetch_add(1, Relaxed);
            // Only the latest modifier event; no ordinary key codes or text.
            let sample = 1_u64 << 63
                | u64::from(event.vkCode & 0xFF)
                | (u64::from(event.scanCode & 0xFFFF) << 8)
                | (u64::from(event.flags & 0xFF) << 24)
                | ((edge == Edge::Up) as u64) << 32;
            self.shared.last.store(sample, Relaxed);
        }
        let Some(key) = key else {
            return Decision::Pass;
        };
        let tag = self.tag;
        let previous = self.engine.failures();
        let decision = self.engine.handle(key, edge, |k, e| inject(k, e, tag));
        self.publish();
        if self.engine.failures() != previous {
            self.shared.notice.store(3, Relaxed);
            unsafe { PostThreadMessageW(GetCurrentThreadId(), RECOVER_FAULT, 0, 0) };
        } else if self.engine.mode() == Mode::Disabled && !self.engine.has_pending() {
            // Uninstall outside the callback, using a harmless deferred message.
            unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP + 17, 0, 0) };
        }
        decision
    }
}

fn vk(key: Key) -> u16 {
    match key {
        Key::LeftWin => 0x5B,
        Key::LeftAlt => 0xA4,
        Key::RightWin => 0x5C,
        Key::RightAlt => 0xA5,
    }
}

fn from_vk(value: u32) -> Option<Key> {
    match value {
        0x5B => Some(Key::LeftWin),
        0xA4 => Some(Key::LeftAlt),
        0x5C => Some(Key::RightWin),
        0xA5 => Some(Key::RightAlt),
        _ => None,
    }
}

fn inject(key: Key, edge: Edge, tag: usize) -> bool {
    // Scan codes and extended flags preserve right/left identity in RDP.
    let (scan, extended) = match key {
        Key::LeftWin => (0x5B, true),
        Key::RightWin => (0x5C, true),
        Key::LeftAlt => (0x38, false),
        Key::RightAlt => (0x38, true),
    };
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if edge == Edge::Up {
        flags |= KEYEVENTF_KEYUP;
    }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: tag,
            },
        },
    };
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) == 1 }
}

unsafe extern "system" fn callback(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code < 0 || code != HC_ACTION as i32 || lp == 0 {
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    let edge = match wp as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => Edge::Down,
        WM_KEYUP | WM_SYSKEYUP => Edge::Up,
        _ => return CallNextHookEx(null_mut(), code, wp, lp),
    };
    let event = &*(lp as *const KBDLLHOOKSTRUCT);
    // No borrow across a reentrant callback: our tag is tested before the
    // state machine is entered, and try_borrow_mut fails open if necessary.
    let tag = TAG_PREFIX | ((std::process::id() as usize) << 32);
    if event.dwExtraInfo == tag && event.flags & LLKHF_INJECTED != 0 {
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    let suppress = RUNTIME.with(|cell| {
        let Ok(mut runtime) = cell.try_borrow_mut() else {
            return false;
        };
        runtime
            .as_mut()
            .is_some_and(|rt| rt.event(event, edge) == Decision::Suppress)
    });
    if suppress {
        1
    } else {
        CallNextHookEx(null_mut(), code, wp, lp)
    }
}

pub fn start() -> Option<Worker> {
    let shared = Arc::new(Shared::default());
    let state = shared.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || unsafe {
        let mut message: MSG = zeroed();
        // Create the thread's message queue before publishing its ID.
        PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
        RUNTIME.with(|cell| {
            *cell.borrow_mut() = Some(Runtime {
                engine: Engine::default(),
                hook: null_mut(),
                tag: TAG_PREFIX | ((std::process::id() as usize) << 32),
                shared: state.clone(),
                inspecting: false,
            });
        });
        if tx.send(GetCurrentThreadId()).is_err() {
            return;
        }
        loop {
            let result = GetMessageW(&mut message, null_mut(), 0, 0);
            if result <= 0 {
                break;
            }
            let keep = RUNTIME.with(|cell| {
                cell.borrow_mut()
                    .as_mut()
                    .is_some_and(|rt| rt.command(message.message))
            });
            if !keep {
                break;
            }
        }
        RUNTIME.with(|cell| {
            if let Some(mut rt) = cell.borrow_mut().take() {
                rt.emergency(true);
                if !rt.hook.is_null() {
                    UnhookWindowsHookEx(rt.hook);
                }
            }
        });
        state.stopped.store(true, Relaxed);
    });
    let id = rx.recv_timeout(Duration::from_secs(3)).ok()?;
    Some(Worker { id, shared })
}
