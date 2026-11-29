use std::error::Error;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    platform::{
        run_return::EventLoopExtRunReturn,
        windows::{IconExtWindows, WindowBuilderExtWindows},
    },
    window::{Icon, WindowBuilder},
};
use wry::{NewWindowResponse, WebContext, WebViewBuilder, WebViewBuilderExtWindows};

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

pub(crate) fn run(paths: &RuntimePaths) -> Result<(), Box<dyn Error>> {
    let Some(_lock) = wait_for_instance(paths)? else {
        return Ok(());
    };
    let mut backend = Backend::start(paths, false)?;
    let origin = format!("{}/", backend.url());
    let navigation_origin = origin.clone();
    let mut event_loop = EventLoop::new();
    let icon = Icon::from_resource(1, None).ok();
    let window = WindowBuilder::new()
        .with_title(APP_NAME)
        .with_window_icon(icon.clone())
        .with_taskbar_icon(icon)
        .with_inner_size(LogicalSize::new(1200., 800.))
        .with_min_inner_size(LogicalSize::new(900., 600.))
        .with_drag_and_drop(false) // Edge handles HTML file drops.
        .with_visible(false)
        .build(&event_loop)?;
    let mut context = WebContext::new(Some(paths.data.join("WebView2")));
    let _webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(&origin)
        .with_initialization_script(
            r#"addEventListener("DOMContentLoaded", () => {
            document.documentElement.dataset.platform = "windows";
        }, { once: true });"#,
        )
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        .with_browser_accelerator_keys(false)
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

    window.set_visible(true);
    let mut exit_error = None;
    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(500));
        match event {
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
