//! One UI event loop owns every product WebView and its activation policy.
use std::sync::Mutex;

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::shell_policy::{Activation, OpenTrigger, View};

#[derive(Default)]
pub struct Shell {
    #[cfg(target_os = "macos")]
    pub(crate) paint: Mutex<crate::window_paint::PaintGate>,
    creation: crate::creation_queue::CreationQueue<WindowRequest>,
    window_ready: Mutex<crate::shell_policy::WindowReadyGate>,
    #[cfg(target_os = "macos")]
    idle_exit: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
}

#[derive(serde::Deserialize)]
#[cfg_attr(windows, allow(dead_code))]
pub(crate) struct TitleTouchLayout {
    pub width: f64,
    pub top: f64,
    pub bottom: f64,
    pub blocked: Vec<[f64; 2]>,
}

#[tauri::command]
pub async fn shell_titlebar_center(
    window: tauri::WebviewWindow,
    touch: Option<TitleTouchLayout>,
) -> Result<Option<f64>, String> {
    #[cfg(target_os = "macos")]
    {
        if window.label() != "main" {
            return Ok(None);
        }
        let (send, receive) = tokio::sync::oneshot::channel();
        window
            .with_webview(move |webview| {
                // SAFETY: with_webview runs on AppKit's main thread and lends the
                // live WKWebView, which inherits NSView, for this callback only.
                let view = unsafe { &*webview.inner().cast::<objc2_app_kit::NSView>() };
                let center = view.window().and_then(|native| {
                    crate::main_window_macos::touch::layout(&native, touch);
                    crate::main_window_macos::traffic_light_center(&native, view)
                });
                let _ = send.send(center);
            })
            .map_err(|error| error.to_string())?;
        receive.await.map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, touch);
        Ok(None)
    }
}

struct WindowRequest(
    View,
    Activation,
    Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
);

fn enqueue(app: &AppHandle, request: WindowRequest) {
    if !app.state::<Shell>().creation.submit(request) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        handle.state::<Shell>().creation.drain(|mut request| {
            let view = request.0;
            let reply = request.2.take();
            #[cfg(windows)]
            let result = execute_request(&handle, request);
            #[cfg(target_os = "macos")]
            let result = {
                let request_handle = handle.clone();
                on_ui(&handle, move || execute_request(&request_handle, request))
            };
            let result = result.map_err(|error| error.to_string());
            if let Err(error) = &result {
                tracing::error!(view = view.label(), %error, "could not open product window");
            }
            if let Some(reply) = reply {
                let _ = reply.send(result);
            }
        });
    });
}

fn execute_request(app: &AppHandle, request: WindowRequest) -> tauri::Result<()> {
    let WindowRequest(view, activation, _) = request;
    #[cfg(windows)]
    {
        // Do not construct a new main window while quitting or handing it
        // to the installer. Recheck on the UI thread at reveal time too.
        if view == View::Main
            && let Some(backend) = app.try_state::<crate::app::Backend>()
            && !backend.allows_main(false)
            && app.get_webview_window(view.label()).is_none()
        {
            return Ok(());
        }
        app.state::<Shell>()
            .window_ready
            .lock()
            .unwrap()
            .request_activation(view, activation);
    }
    #[cfg(not(windows))]
    let _ = activation;
    let result = create_normal(app, view);
    if result.is_err() {
        #[cfg(windows)]
        app.state::<Shell>()
            .window_ready
            .lock()
            .unwrap()
            .take_activation(view.label());
        let app = app.clone();
        let _ = on_ui(&app.clone(), move || {
            sync_activation(&app);
            Ok(())
        });
    }
    result
}

/// UI callbacks must only enqueue. WebView2's native creation pump can reenter
/// IPC/tray/window callbacks while Wry owns its WebContext mutex. One worker
/// drains all window requests, with no gate held across construction.
/// AppKit constructors are dispatched to its main thread by that worker; the
/// reentrant UI thread never waits for the worker or starts another constructor.
pub fn open_normal(app: &AppHandle, view: View) {
    open_with_activation(app, view, OpenTrigger::Launch.activation());
}

pub fn open_with_activation(app: &AppHandle, view: View, activation: Activation) {
    enqueue(app, WindowRequest(view, activation, None));
}

#[tauri::command]
pub async fn shell_open(app: AppHandle, view: View) -> Result<(), String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    enqueue(
        &app,
        WindowRequest(view, OpenTrigger::WindowAction.activation(), Some(send)),
    );
    receive.await.map_err(|error| {
        tracing::error!(view = view.label(), %error, "window creation worker ended without a result");
        error.to_string()
    })?
}

#[tauri::command]
pub fn shell_close(app: AppHandle, window: tauri::WebviewWindow) {
    let label = window.label().to_owned();
    crate::app::on_main(&app, move |app| {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
        }
    });
}

fn builder(app: &AppHandle, view: View) -> WebviewWindowBuilder<'_, tauri::Wry, AppHandle> {
    // App URLs preserve the query in both devUrl and the embedded asset protocol.
    let path = format!("index.html?view={}", view.label());
    let builder = WebviewWindowBuilder::new(app, view.label(), WebviewUrl::App(path.into()))
        .title("Oink")
        .initialization_script(crate::app::ERROR_REPORTER)
        .initialization_script(crate::system_locale::initialization_script());
    #[cfg(target_os = "macos")]
    let builder = if view == View::Main && objc2::available!(macos = 27.0) {
        builder.initialization_script("window.__OINK_TITLE_TOUCH__ = true;")
    } else {
        builder
    };
    #[cfg(windows)]
    let builder = {
        let builder = builder.data_directory(oink_foundation::paths::data_dir().join("WebView2"));
        if view == View::Main && !app.state::<crate::app::Backend>().startup.ready() {
            builder.initialization_script(crate::system_locale::startup_language_script())
        } else {
            builder
        }
    };
    builder
}

#[tauri::command]
pub fn shell_ready(app: AppHandle, window: tauri::WebviewWindow, generation: u32) {
    if View::from_label(window.label()).is_none() {
        return;
    }
    #[cfg(target_os = "macos")]
    tracing::debug!(view = window.label(), generation, "window presentation: DOM ready");
    crate::app::on_main(&app, move |app| {
        let ready = {
            let shell = app.state::<Shell>();
            let mut gate = shell.window_ready.lock().unwrap();
            gate.ready(window.label(), generation)
        };
        if ready && let Err(error) = show_normal(app, &window) {
            tracing::error!(view = window.label(), %error, "could not reveal ready product window");
        }
    });
}

#[tauri::command]
pub fn shell_start_title_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if window.label() == View::Main.label() {
        let app = window.app_handle().clone();
        return on_ui(&app, move || crate::main_window_macos::start_title_drag(&window))
            .map_err(|error| error.to_string());
    }
    let _ = window;
    Ok(())
}

fn create_normal(app: &AppHandle, view: View) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    {
        crate::app_icon::dock(app, true);
        app.set_activation_policy(tauri::ActivationPolicy::Regular)?;
        crate::app_icon::dock(app, true);
    }
    let label = view.label();
    let created = app.get_webview_window(label).is_none();
    if created {
        tracing::info!(view = label, "creating product window");
        let (width, height) = match view {
            View::Main => (1040.0, 680.0),
            View::About => (360.0, 500.0),
            View::Quit => (480.0, 320.0),
        };
        // The transparent gutter contains only the web silhouette's shadow.
        // Keep the actual product content at its original size/minimum.
        let gutter = if view == View::Main { 24.0 } else { 0.0 };
        let builder = builder(app, view)
            .inner_size(width + gutter * 2.0, height + gutter * 2.0)
            .center()
            .visible(false)
            .focused(false);
        let builder = if view == View::Main {
            builder
                .visible(false)
                // Tauri/Wry clears both the native backing and WebView backing
                // (including WKWebView drawsBackground/underPageBackgroundColor).
                // Disabling the system shadow avoids a rounded rectangle behind
                // the CSS superellipse. About keeps its ordinary native frame.
                .transparent(true)
                .background_color(tauri::window::Color(0, 0, 0, 0))
                .shadow(false)
        } else {
            builder
                .resizable(false)
                .maximizable(false)
                .minimizable(view != View::About)
        };
        #[cfg(target_os = "macos")]
        let builder = if view == View::Main {
            // Native tiling uses these minimums. The visible-edge tracker
            // preserves the larger limit for an ordinary manual resize.
            builder.min_inner_size(640.0, 480.0)
        } else {
            builder
        };
        #[cfg(windows)]
        let builder = if view == View::Main {
            builder.min_inner_size(820.0 + gutter * 2.0, 560.0 + gutter * 2.0)
        } else {
            builder
        };
        #[cfg(target_os = "macos")]
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            // Keep the prototype's inset. The web toolbar aligns to the actual
            // native control bounds via shell_titlebar_center: this inset alone
            // produces different visible centres on macOS 14 and 26.
            .traffic_light_position(tauri::LogicalPosition::new(18.0 + gutter, 24.0 + gutter));
        #[cfg(windows)]
        let builder = builder.decorations(view == View::About).shadow(view != View::Main);
        #[cfg(windows)]
        let builder = if view == View::Main {
            // Our receiver follows late/reparented browser HWNDs. Wry 0.57's
            // one-shot registration races those windows on Windows 11.
            builder.disable_drag_drop_handler()
        } else {
            builder
        };
        let generation = app.state::<Shell>().window_ready.lock().unwrap().begin_creation(label);
        let builder = builder.initialization_script(format!(
            "Object.defineProperty(window, '__OINK_WINDOW_GENERATION__', {{value: {generation}}});"
        ));
        let window = match builder.build() {
            Ok(window) => window,
            Err(error) => {
                app.state::<Shell>().window_ready.lock().unwrap().forget(label);
                return Err(error);
            }
        };
        #[cfg(windows)]
        if view == View::Main {
            crate::local_drop_windows::attach(&window)?;
        }
        #[cfg(target_os = "macos")]
        if view == View::Main {
            crate::main_window_macos::prepare(&window)?;
            crate::local_drop::attach(&window)?;
        }
        // React first acknowledges committed DOM/theme and fonts. On macOS,
        // show_normal then waits for WebKit's native drawing barrier while the
        // window remains ordered out; hidden rAF is not a drawing barrier.
    }
    if let Some(window) = app.get_webview_window(label) {
        tracing::info!(view = label, "product window prepared");
        #[cfg(windows)]
        return finish_normal_windows(app, window, created, created && view == View::Main);
        #[cfg(target_os = "macos")]
        {
            let reveal = {
                let shell = app.state::<Shell>();
                let mut gate = shell.window_ready.lock().unwrap();
                if created {
                    gate.created(label)
                } else {
                    gate.can_show(label)
                }
            };
            if reveal {
                show_normal(app, &window)?;
            }
        }
    }
    Ok(())
}

/// The worker may wait for native UI work, but UI callbacks never wait for the
/// creation queue. The one-slot channel also supports an inline main-thread call.
fn on_ui(app: &AppHandle, f: impl FnOnce() -> tauri::Result<()> + Send + 'static) -> tauri::Result<()> {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = send.send(f());
    })?;
    receive.recv().map_err(|_| tauri::Error::FailedToReceiveMessage)?
}

#[cfg(windows)]
fn finish_normal_windows(
    app: &AppHandle,
    window: tauri::WebviewWindow,
    created: bool,
    prepare_main: bool,
) -> tauri::Result<()> {
    let handle = app.clone();
    on_ui(app, move || {
        crate::cursor_dispatch_windows::prepare(&window)?;
        // Win32 child creation and subclassing require the owning UI thread.
        if prepare_main {
            crate::main_window_windows::prepare(&window)?;
        }
        let reveal = {
            let shell = handle.state::<Shell>();
            let mut gate = shell.window_ready.lock().unwrap();
            if created {
                gate.created(window.label())
            } else {
                gate.can_show(window.label())
            }
        };
        if reveal {
            show_normal(&handle, &window)?;
        }
        Ok(())
    })
}

#[cfg(target_os = "macos")]
fn show_normal(app: &AppHandle, window: &tauri::WebviewWindow) -> tauri::Result<()> {
    crate::window_paint_macos::show(app, window)
}

#[cfg(windows)]
fn show_normal(app: &AppHandle, window: &tauri::WebviewWindow) -> tauri::Result<()> {
    let activation = app
        .state::<Shell>()
        .window_ready
        .lock()
        .unwrap()
        .take_activation(window.label());
    let visible = window.is_visible()?;
    if window.label() == View::Main.label()
        && let Some(backend) = app.try_state::<crate::app::Backend>()
        && !backend.allows_main(visible)
    {
        return Ok(());
    }
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, SW_RESTORE, SW_SHOWNOACTIVATE, SetForegroundWindow, ShowWindow,
    };
    let minimized = window.is_minimized()?;
    let hwnd = windows::Win32::Foundation::HWND(window.hwnd()?.0);
    // SAFETY: compare the current foreground handle without dereferencing it.
    if visible && !minimized && unsafe { GetForegroundWindow() } == hwnd {
        return Ok(());
    }
    crate::app_icon::prepare_window(app, window);
    // A covered window needs only activation. Showing it again could reset
    // its maximized placement. Restore an iconic window on explicit opens.
    // SAFETY: the live product HWND belongs to this UI thread.
    unsafe {
        if !visible || minimized {
            let command = if minimized && activation == Activation::User {
                SW_RESTORE
            } else {
                SW_SHOWNOACTIVATE
            };
            let _ = ShowWindow(hwnd, command);
        }
        // Tao's set_focus falls back to injecting Alt when Windows refuses
        // activation. Never synthesize input or bypass foreground policy.
        if activation == Activation::User && !SetForegroundWindow(hwnd).as_bool() {
            tracing::warn!(view = window.label(), "Windows declined foreground activation");
        }
    }
    tracing::info!(view = window.label(), "ready product window shown");
    crate::live_views::refresh(app);
    Ok(())
}

pub fn sync_activation(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let normal = app
            .webview_windows()
            .keys()
            .any(|label| View::from_label(label).is_some());
        let policy = if normal {
            tauri::ActivationPolicy::Regular
        } else {
            tauri::ActivationPolicy::Accessory
        };
        if normal {
            crate::app_icon::dock(app, true);
        }
        if let Err(error) = app.set_activation_policy(policy) {
            tracing::error!(%error, "activation policy failed");
        }
        let shell = app.state::<Shell>();
        let mut timer = shell.idle_exit.lock().unwrap();
        if let Some(timer) = timer.take() {
            timer.abort();
        }
        if app.webview_windows().is_empty() {
            let app = app.clone();
            *timer = Some(tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                crate::app::on_main(&app, |app| {
                    if app.webview_windows().is_empty() {
                        app.exit(0);
                    }
                });
            }));
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

pub fn shutdown(app: &AppHandle) {
    app.state::<crate::app::Backend>().control.lock().unwrap().take();
    if let Some(remote) = &app.state::<crate::app::Backend>().remote {
        remote.stop_following();
    }
    crate::app::shutdown_capture(app);
}

pub fn window_destroyed(app: &AppHandle, label: &str) {
    #[cfg(target_os = "macos")]
    app.state::<Shell>().paint.lock().unwrap().cancel(label);
    app.state::<Shell>().window_ready.lock().unwrap().forget(label);
    #[cfg(target_os = "macos")]
    if label == "main" {
        crate::main_window_macos::closed();
    }
    sync_activation(app);
}

#[cfg(all(test, windows))]
#[path = "shell_desktop_tests.rs"]
mod desktop_tests;
