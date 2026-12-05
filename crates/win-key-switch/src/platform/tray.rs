use super::hook::{self, Worker};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering::Relaxed;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const TRAY: u32 = WM_APP + 1;
const ID_TOGGLE: u32 = 1;
const ID_STOP: u32 = 2;
const ID_INSPECT: u32 = 3;
const ID_RIGHT: u32 = 4;
const ID_QUIT: u32 = 5;
const HOT_TOGGLE: i32 = 1;
const HOT_STOP: i32 = 2;

struct App {
    worker: Worker,
    hwnd: HWND,
    label: HWND,
    taskbar_created: u32,
    hot_toggle: bool,
    hot_stop: bool,
    session_notifications: bool,
    last_tip: String,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

unsafe fn alert(message: &str) {
    MessageBoxW(
        null_mut(),
        wide(message).as_ptr(),
        wide("Win Key Switch").as_ptr(),
        MB_OK | MB_ICONWARNING,
    );
}

fn mode_text(mode: u8) -> &'static str {
    match mode {
        1 => "WIN / 已启用（待实际验证）",
        2 => "等待修饰键释放",
        3 => "故障 / 停止新转换",
        _ => "DEF / 默认",
    }
}

impl App {
    fn command(&self, command: u32) {
        if !self.worker.command(command) {
            unsafe { alert("键盘工作线程不可用。请释放按键并重新启动程序。") };
        }
    }

    unsafe fn tray(&mut self, action: u32) -> bool {
        let s = &self.worker.shared;
        let tip = format!(
            "Win Key Switch 0.1.0 | {} | 注入 {}",
            mode_text(s.mode.load(Relaxed)),
            s.injected.load(Relaxed)
        );
        if action == NIM_MODIFY && tip == self.last_tip {
            return true;
        }
        let mut data: NOTIFYICONDATAW = zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        for (dst, src) in data.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *dst = src;
        }
        let ok = Shell_NotifyIconW(action, &data) != 0;
        if ok {
            self.last_tip = tip;
        }
        ok
    }

    unsafe fn refresh(&mut self) {
        let s = &self.worker.shared;
        if s.stopped.load(Relaxed) && !s.quit_ready.load(Relaxed) {
            PostQuitMessage(1);
            return;
        }
        if s.quit_ready.load(Relaxed) {
            PostQuitMessage(0);
            return;
        }
        let notice = match s.notice.load(Relaxed) {
            1 => "请释放 Win/Alt，或先关闭当前映射。",
            2 => "Hook 安装失败，未启用。",
            3 => "注入或恢复失败：请释放修饰键并执行紧急恢复。",
            5 => "Hook 卸载失败。",
            _ => "在远程 Mac 键盘上测试 Command、Option 和连续 Tab。",
        };
        let sample = s.last.load(Relaxed);
        let last = if sample == 0 {
            "尚无修饰键事件".to_owned()
        } else {
            let vk = sample & 0xFF;
            let scan = (sample >> 8) & 0xFFFF;
            let flags = (sample >> 24) & 0xFF;
            let up = sample & (1 << 32) != 0;
            let name = match vk {
                0x5B => "Left Win",
                0x5C => "Right Win",
                0xA4 => "Left Alt",
                0xA5 => "Right Alt",
                0xA2 => "Left Ctrl",
                0xA3 => "Right Ctrl",
                0xA0 => "Left Shift",
                0xA1 => "Right Shift",
                _ => "Modifier",
            };
            format!(
                "{name} {} | VK 0x{vk:02X} | Scan 0x{scan:02X} | flags 0x{flags:02X}",
                if up { "Up" } else { "Down" }
            )
        };
        if IsWindowVisible(self.hwnd) != 0 {
            let text = format!(
                "Win Key Switch 0.1.0 · 远程输入验证版\r\n\r\n状态：{}\r\nHook 已请求安装：{}  |  检测：{}\r\n\r\n最近修饰键：{}\r\n捕获事件：{}  修饰键：{}\r\n成功注入边沿：{}  失败：{}\r\n持有目标掩码：0x{:02X}（Win/Alt 左右四位）\r\n\r\n快捷键：Ctrl+Shift+F9 {}；Ctrl+Shift+F8 {}\r\n会话通知：{}\r\n{}\r\n\r\n不记录普通键码、文字或密码。关闭窗口停止检测。\r\n右键托盘可切换模式及紧急恢复。",
                mode_text(s.mode.load(Relaxed)),
                s.installed.load(Relaxed),
                s.inspecting.load(Relaxed),
                last,
                s.events.load(Relaxed),
                s.modifiers.load(Relaxed),
                s.injected.load(Relaxed),
                s.failures.load(Relaxed),
                s.owned.load(Relaxed),
                if self.hot_toggle { "OK" } else { "冲突" },
                if self.hot_stop { "OK" } else { "冲突" },
                if self.session_notifications { "OK" } else { "未注册" },
                notice
            );
            SetWindowTextW(self.label, wide(&text).as_ptr());
        }
        self.tray(NIM_MODIFY);
    }

    unsafe fn menu(&self) -> u32 {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        let s = &self.worker.shared;
        let status = mode_text(s.mode.load(Relaxed));
        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(status).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(
            menu,
            MF_STRING,
            ID_TOGGLE as usize,
            wide("切换默认 / Windows 布局    Ctrl+Shift+F9").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            ID_STOP as usize,
            wide("紧急恢复默认    Ctrl+Shift+F8").as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING,
            ID_INSPECT as usize,
            wide("远程按键检测…").as_ptr(),
        );
        let check = if s.right.load(Relaxed) { MF_CHECKED } else { MF_UNCHECKED };
        let disabled = if s.mode.load(Relaxed) == 0 { 0 } else { MF_GRAYED };
        AppendMenuW(
            menu,
            MF_STRING | check | disabled,
            ID_RIGHT as usize,
            wide("交换右 Win/Alt（可能影响 AltGr）").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, ID_QUIT as usize, wide("退出").as_ptr());
        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(self.hwnd);
        let choice = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            self.hwnd,
            null(),
        ) as u32;
        PostMessageW(self.hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        choice
    }
}

unsafe fn inspect() {
    let hwnd = APP.with(|cell| {
        let app = cell.borrow();
        let app = app.as_ref().unwrap();
        app.command(hook::INSPECT_ON);
        app.hwnd
    });
    ShowWindow(hwnd, SW_SHOW);
    SetForegroundWindow(hwnd);
}

unsafe fn action(id: u32) {
    if id == ID_INSPECT {
        inspect();
        return;
    }
    let message = match id {
        ID_TOGGLE => hook::TOGGLE,
        ID_STOP => hook::EMERGENCY,
        ID_RIGHT => hook::RIGHT,
        ID_QUIT => hook::QUIT,
        _ => return,
    };
    APP.with(|cell| {
        if let Some(app) = cell.borrow().as_ref() {
            app.command(message);
        }
    });
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    // Window creation can call us before APP has been installed.
    let taskbar = APP.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|app| app.as_ref().map(|a| a.taskbar_created))
    });
    if taskbar == Some(message) && message != 0 {
        APP.with(|cell| {
            if let Ok(mut state) = cell.try_borrow_mut() {
                if let Some(app) = state.as_mut() {
                    app.tray(NIM_ADD);
                }
            }
        });
        return 0;
    }
    match message {
        TRAY => {
            match lp as u32 {
                WM_LBUTTONUP => action(ID_TOGGLE),
                WM_RBUTTONUP => {
                    let choice = APP.with(|cell| {
                        // TrackPopupMenu runs a nested message loop. The
                        // timer and session notifications use try_borrow.
                        cell.try_borrow().ok().and_then(|a| a.as_ref().map(|app| app.menu())).unwrap_or(0)
                    });
                    action(choice);
                }
                _ => {}
            }
            0
        }
        WM_HOTKEY => {
            match wp as i32 {
                HOT_TOGGLE => action(ID_TOGGLE),
                HOT_STOP => action(ID_STOP),
                _ => {}
            }
            0
        }
        WM_TIMER => {
            APP.with(|cell| {
                if let Ok(mut app) = cell.try_borrow_mut() {
                    if let Some(app) = app.as_mut() {
                        app.refresh();
                    }
                }
            });
            0
        }
        // WM_WTSSESSION_CHANGE: remote disconnect(4), console disconnect(2),
        // lock(7), logoff(6), connect(1/3) and unlock(8) retry cleanup.
        // PBT_APMSUSPEND(4), PBT_APMRESUMEAUTOMATIC(18).
        0x02B1 | WM_POWERBROADCAST => {
            if (message == 0x02B1 && matches!(wp, 1 | 2 | 3 | 4 | 6 | 7 | 8))
                || (message == WM_POWERBROADCAST && matches!(wp, 4 | 18))
            {
                APP.with(|cell| {
                    if let Ok(app) = cell.try_borrow() {
                        if let Some(app) = app.as_ref() {
                            app.command(hook::SESSION_RESET);
                        }
                    }
                });
            }
            1
        }
        WM_CLOSE => {
            APP.with(|cell| {
                if let Ok(app) = cell.try_borrow() {
                    if let Some(app) = app.as_ref() {
                        app.command(hook::INSPECT_OFF);
                    }
                }
            });
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        WM_QUERYENDSESSION => {
            APP.with(|cell| {
                if let Ok(app) = cell.try_borrow() {
                    if let Some(app) = app.as_ref() {
                        app.command(hook::SESSION_RESET);
                    }
                }
            });
            1
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub fn run() {
    unsafe {
        let mutex = CreateMutexW(null(), 0, wide("Local\\WinKeySwitch.v1").as_ptr());
        let error = GetLastError();
        if mutex.is_null() {
            alert("无法创建单实例锁。");
            return;
        }
        if error == ERROR_ALREADY_EXISTS {
            CloseHandle(mutex);
            alert("当前会话已有 Win Key Switch，请检查系统托盘。");
            return;
        }
        let Some(worker) = hook::start() else {
            CloseHandle(mutex);
            alert("无法启动键盘工作线程。");
            return;
        };
        let instance = GetModuleHandleW(null());
        let class_name = wide("WinKeySwitchWindow");
        let mut class: WNDCLASSW = zeroed();
        class.hInstance = instance;
        class.lpszClassName = class_name.as_ptr();
        class.lpfnWndProc = Some(window_proc);
        class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        class.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        class.hbrBackground = (6_usize) as _;
        if RegisterClassW(&class) == 0 {
            alert("窗口注册失败。");
            worker.command(hook::QUIT);
            CloseHandle(mutex);
            return;
        }
        let hwnd = CreateWindowExW(
            0, class_name.as_ptr(), wide("Win Key Switch - 按键检测").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT, CW_USEDEFAULT, 760, 420,
            null_mut(), null_mut(), instance, null(),
        );
        if hwnd.is_null() {
            alert("窗口创建失败。");
            worker.command(hook::QUIT);
            CloseHandle(mutex);
            return;
        }
        let label = CreateWindowExW(
            0, wide("STATIC").as_ptr(), wide("").as_ptr(),
            WS_CHILD | WS_VISIBLE, 16, 12, 710, 360,
            hwnd, null_mut(), instance, null(),
        );
        if label.is_null() {
            alert("诊断控件创建失败。");
            DestroyWindow(hwnd);
            worker.command(hook::QUIT);
            CloseHandle(mutex);
            return;
        }
        let hot_toggle = RegisterHotKey(hwnd, HOT_TOGGLE, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x78) != 0;
        let hot_stop = RegisterHotKey(hwnd, HOT_STOP, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, 0x77) != 0;
        let session_notifications = WTSRegisterSessionNotification(hwnd, 0) != 0;
        let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
        let mut app = App {
            worker, hwnd, label, taskbar_created, hot_toggle, hot_stop,
            session_notifications, last_tip: String::new(),
        };
        let tray_ok = app.tray(NIM_ADD);
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        if !tray_ok {
            alert("系统托盘注册失败。请重新启动程序。");
            APP.with(|cell| cell.borrow().as_ref().unwrap().command(hook::QUIT));
        }
        if SetTimer(hwnd, 1, 250, None) == 0 {
            alert("诊断定时器创建失败，退出程序。");
            APP.with(|cell| cell.borrow().as_ref().unwrap().command(hook::QUIT));
            PostQuitMessage(0);
        }
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        APP.with(|cell| {
            if let Some(mut app) = cell.borrow_mut().take() {
                app.tray(NIM_DELETE);
                app.command(hook::QUIT);
            }
        });
        KillTimer(hwnd, 1);
        UnregisterHotKey(hwnd, HOT_TOGGLE);
        UnregisterHotKey(hwnd, HOT_STOP);
        if session_notifications {
            WTSUnRegisterSessionNotification(hwnd);
        }
        DestroyWindow(hwnd);
        CloseHandle(mutex);
    }
}
