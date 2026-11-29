use std::cell::RefCell;
use std::collections::VecDeque;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tao::{
    dpi::{LogicalSize, PhysicalPosition},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    monitor::MonitorHandle,
    platform::{
        run_return::EventLoopExtRunReturn,
        windows::{
            IconExtWindows, MonitorHandleExtWindows, WindowBuilderExtWindows, WindowExtWindows,
        },
    },
    window::{Icon, WindowBuilder},
};
use webview2_com::{
    DownloadStartingEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_4, ICoreWebView2Deferral, ICoreWebView2DownloadStartingEventArgs,
    },
    take_pwstr,
};
use windows_core::{HSTRING, Interface, PWSTR};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITORINFO},
    UI::{HiDpi::AdjustWindowRectExForDpi, WindowsAndMessaging::WS_OVERLAPPEDWINDOW},
};
use wry::{
    NewWindowResponse, ScrollBarStyle, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

use crate::{
    APP_NAME,
    runtime::{Backend, BackendStatus, RuntimePaths},
    windows_shell,
};

pub(crate) fn instance_lock(paths: &RuntimePaths) -> io::Result<Option<File>> {
    fs::create_dir_all(&paths.data)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.data.join("desktop.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn wait_for_instance(paths: &RuntimePaths) -> Result<Option<File>, Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Bridge {
        pid: u32,
    }

    let exe = std::env::current_exe()?.canonicalize()?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(lock) = instance_lock(paths)? {
            return Ok(Some(lock));
        }
        let bridge = fs::read(paths.data.join("bridge.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Bridge>(&bytes).ok());
        if let Some(bridge) = bridge {
            let process =
                windows_shell::process_exe(bridge.pid).and_then(|path| path.canonicalize().ok());
            if process.as_ref() == Some(&exe) && windows_shell::activate(bridge.pid) {
                return Ok(None);
            }
        }
        if Instant::now() >= deadline {
            return Err(
                "PDF Translator is already running but its window could not be activated.".into(),
            );
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn external_url(url: &str) {
    if let Ok(url) = reqwest::Url::parse(url) {
        if matches!(url.scheme(), "http" | "https") {
            let _ = windows_shell::open(url.as_str().as_ref());
        }
    }
}

enum DesktopEvent {
    SaveDownload,
}

struct SaveDownload {
    args: ICoreWebView2DownloadStartingEventArgs,
    deferral: ICoreWebView2Deferral,
    name: OsString,
}

impl SaveDownload {
    fn complete(self, owner: HWND) {
        let result = windows_shell::save_path(owner, &self.name);
        unsafe {
            match result {
                Ok(Some(path))
                    if self
                        .args
                        .SetResultFilePath(&HSTRING::from(path.as_os_str()))
                        .is_ok() => {}
                Ok(Some(_)) => {
                    let _ = self.args.SetCancel(true);
                    windows_shell::show_error("无法设置下载保存位置。");
                }
                Ok(None) => {
                    let _ = self.args.SetCancel(true);
                }
                Err(error) => {
                    let _ = self.args.SetCancel(true);
                    windows_shell::show_error(&error.to_string());
                }
            }
            let _ = self.deferral.Complete();
        }
    }
}

fn prompt_for_downloads(
    webview: &WebView,
    origin: String,
    proxy: EventLoopProxy<DesktopEvent>,
) -> windows_core::Result<Rc<RefCell<VecDeque<SaveDownload>>>> {
    let pending = Rc::new(RefCell::new(VecDeque::new()));
    let queue = pending.clone();
    unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_4>()?
            .add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut uri = PWSTR::null();
                    args.DownloadOperation()?.Uri(&mut uri)?;
                    let uri = take_pwstr(uri);
                    if !uri.starts_with(&origin) {
                        args.SetCancel(true)?;
                        return Ok(());
                    }
                    let mut suggested = PWSTR::null();
                    args.ResultFilePath(&mut suggested)?;
                    let name = PathBuf::from(take_pwstr(suggested))
                        .file_name()
                        .unwrap_or_else(|| OsStr::new("download"))
                        .to_os_string();
                    args.SetHandled(true)?;
                    let deferral = args.GetDeferral()?;
                    // Modal UI must run after returning from WebView2's COM callback.
                    if proxy.send_event(DesktopEvent::SaveDownload).is_ok() {
                        queue.borrow_mut().push_back(SaveDownload {
                            args,
                            deferral,
                            name,
                        });
                    } else {
                        let cancel = args.SetCancel(true);
                        deferral.Complete()?;
                        cancel?;
                    }
                    Ok(())
                })),
                &mut 0,
            )?;
    }
    Ok(pending)
}

fn place_window(builder: WindowBuilder, monitor: Option<MonitorHandle>) -> WindowBuilder {
    let initial = LogicalSize::new(980., 638.);
    let minimum = LogicalSize::new(920., 620.);
    let builder = builder
        .with_inner_size(initial)
        .with_min_inner_size(minimum);
    let Some(monitor) = monitor else {
        return builder;
    };
    let scale = monitor.scale_factor();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut frame = RECT::default();
    unsafe {
        if GetMonitorInfoW(monitor.hmonitor() as _, &mut info) == 0
            || AdjustWindowRectExForDpi(
                &mut frame,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                (scale * 96.).round() as u32,
            ) == 0
        {
            return builder;
        }
    }
    let area = info.rcWork;
    let (area_width, area_height) = (area.right - area.left, area.bottom - area.top);
    let (frame_width, frame_height) = (frame.right - frame.left, frame.bottom - frame.top);
    let available_width = f64::from((area_width - frame_width).max(1)) / scale;
    let available_height = f64::from((area_height - frame_height).max(1)) / scale;
    let fit = |size: LogicalSize<f64>| {
        LogicalSize::new(
            size.width.min(available_width),
            size.height.min(available_height),
        )
    };
    let inner = fit(initial);
    let outer_width = (inner.width * scale).round() as i32 + frame_width;
    let outer_height = (inner.height * scale).round() as i32 + frame_height;
    builder
        .with_inner_size(inner)
        .with_min_inner_size(fit(minimum))
        .with_position(PhysicalPosition::new(
            area.left + (area_width - outer_width) / 2,
            area.top + (area_height - outer_height) / 2,
        ))
}

pub(crate) fn run(paths: &RuntimePaths) -> Result<(), Box<dyn Error>> {
    let Some(_lock) = wait_for_instance(paths)? else {
        return Ok(());
    };
    let mut backend = Backend::start(paths, false)?;
    let origin = format!("{}/", backend.url());
    let navigation_origin = origin.clone();
    let mut event_loop = EventLoopBuilder::<DesktopEvent>::with_user_event().build();
    let icon = Icon::from_resource(1, None).ok();
    let builder = WindowBuilder::new()
        .with_title(APP_NAME)
        .with_window_icon(icon.clone())
        .with_taskbar_icon(icon)
        .with_drag_and_drop(false) // Edge handles HTML file drops.
        .with_visible(false);
    let window = place_window(builder, event_loop.primary_monitor()).build(&event_loop)?;
    let mut context = WebContext::new(Some(paths.data.join("WebView2")));
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(&origin)
        .with_initialization_script(
            r#"addEventListener("DOMContentLoaded", () => {
            document.documentElement.dataset.platform = "windows";
        }, { once: true });"#,
        )
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        .with_browser_accelerator_keys(false)
        .with_scroll_bar_style(ScrollBarStyle::FluentOverlay)
        .with_navigation_handler(move |url| {
            if url.starts_with(&navigation_origin) || url == "about:blank" {
                return true;
            }
            external_url(&url);
            false
        })
        .with_new_window_req_handler(|url, _| {
            external_url(&url);
            NewWindowResponse::Deny
        })
        .build(&window)
        .map_err(|error| format!("Could not initialize Microsoft Edge WebView2 ({error})."))?;

    let downloads = prompt_for_downloads(&webview, origin, event_loop.create_proxy())?;
    window.set_visible(true);
    let _ = webview.focus();
    let mut exit_error = None;
    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(500));
        match event {
            Event::UserEvent(DesktopEvent::SaveDownload) => {
                let download = downloads.borrow_mut().pop_front();
                if let Some(download) = download {
                    download.complete(window.hwnd() as HWND);
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *flow = ControlFlow::Exit,
            Event::MainEventsCleared => {
                if let Ok(BackendStatus::Exited(status)) = backend.poll() {
                    exit_error = Some(format!(
                        "The local service exited ({status}). See {}.",
                        paths.log.display()
                    ));
                    *flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
    exit_error.map_or(Ok(()), |error| Err(error.into()))
}
