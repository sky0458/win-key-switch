# Win Key Switch v0.1.0 · 阶段一验证版

安装在被控端 Windows（目标：Windows 10 1809 build 17763 及以上，x64）。Mac 远程控制 Windows 时，把 Windows 实际收到的左 Win ↔ 左 Alt 互换；Ctrl、Shift、普通键原样传递。右侧互换默认关闭（AltGr 兼容）。

## 使用

1. 解压并运行 win-key-switch.exe，不需要安装服务或驱动。启动默认关闭。
2. 右键系统托盘 → 远程按键检测，按远程 Command、Option、Ctrl 后分别松开，确认 Windows 实际收到的 VK。
3. 若 Command 到达为 Win、Option 为 Alt，左键托盘或 Ctrl+Shift+F9 启用；如客户端已转换，不应重复启用。
4. 按住 Command 连续按 Tab 10 次，松开后确认切换；再测试 Command+Shift+Tab、Option+E、Ctrl+C/V。
5. Ctrl+Shift+F8 或右键紧急恢复。正常切换等待当前映射修饰键释放；断开、锁屏、休眠尝试释放已注入目标并恢复默认。

F12 被 Windows 保留供调试器使用，因此预览版改用 Ctrl+Shift+F9/F8，避开受映射的 Win/Alt。

## 边界

- Hook 作用于当前交互桌面的可见事件，包括本地键盘；不声称能可靠区分远程来源。若 Mac 客户端截获 Cmd+Tab，Windows 无法补发。若客户端发送了真实的修饰键 up，程序不能推断物理键仍按住。
- SendInput 受 UIPI、会话及安全桌面限制；不能保证管理员窗口、登录页或 UAC 可用。注入失败时停止新增转换并尝试清理；若释放失败，保留状态供重试。
- WH_KEYBOARD_LL 可能被系统静默卸载，安装成功不等于实际捕获。检测器仅显示当前最近修饰键及计数，不保存普通键码、文字、历史或网络数据。关闭检测后清除最近样本。
- 紧急恢复可能放行随后到来的未匹配 source up；强制结束进程无法保证释放此前注入的按键。VNC 断开不一定有系统会话通知。
- 仅 x64；尚无 1809 真机或真实远程切换器测试结果。CI 在新版 Windows Runner 构建，不代表 1809 已验证。此阶段不包含配置文件、登录启动或组合键语义映射。
- 源码依赖固定 Rust 1.85.1 / windows-sys 0.59.0；静态 CRT。发布包未签名。

## 构建

在 Windows 执行 cargo test --workspace，cargo build --release --target x86_64-pc-windows-msvc。GitHub Actions 上传 EXE、README 及 SHA256。
