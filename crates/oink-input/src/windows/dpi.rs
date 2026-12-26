//! Per-Monitor-V2 DPI 感知。
//!
//! 进程级：backend 创建时调用 `SetProcessDpiAwarenessContext(PMv2)`。如果宿主程序已经通过清单或 API
//! 设成了别的模式，这次调用会失败（进程级感知只能设置一次），这时退而在本模块自己的线程和调用里用
//! `SetThreadDpiAwarenessContext` 切到 PMv2，结果仍是物理像素。

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};

/// 把进程设为 PMv2。进程级感知只能设置一次，已经设置过时调用会失败，忽略即可：
/// 本模块读坐标时总会用 [`ThreadDpiGuard`] 切换线程。
/// 不要用 `GetDpiAwarenessContextForProcess` 回头确认：它从 1903 才有，静态导入会让程序在
/// Windows 10 1809（build 17763）上无法启动。
pub(crate) fn set_process_per_monitor_v2() {
    // SAFETY: 只传入系统预定义的 DPI 上下文常量。
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// 作用域内把当前线程切到 PMv2，离开时恢复。
#[derive(Debug)]
pub(crate) struct ThreadDpiGuard(DPI_AWARENESS_CONTEXT);

impl ThreadDpiGuard {
    pub(crate) fn per_monitor_v2() -> Self {
        // SAFETY: 只传入系统预定义的 DPI 上下文常量；返回旧值，在 Drop 中恢复。
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for ThreadDpiGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: 恢复构造时取得的旧上下文。
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}
