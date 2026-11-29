use std::{
    env, fs,
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION, System::RemoteDesktop::ProcessIdToSessionId,
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY},
};

use super::{BUNDLED_XPI, PLUGIN_ID, PLUGIN_XPI_NAME, SqliteColRow, SqliteRow, ZoteroItemInfo};
use crate::windows_shell;

#[derive(Debug)]
struct Profile {
    name: String,
    path: PathBuf,
    default: bool,
}

#[derive(Deserialize)]
struct PluginMarker {
    pid: u32,
    version: String,
    profile: PathBuf,
}

fn zotero_app() -> Option<PathBuf> {
    for key in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let root = RegKey::predef(key);
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            if let Ok(reg) = root.open_subkey_with_flags(
                r"Software\Microsoft\Windows\CurrentVersion\App Paths\zotero.exe",
                KEY_READ | view,
            ) {
                if let Ok(value) = reg.get_value::<String, _>("") {
                    let exe = PathBuf::from(value.trim_matches('"'));
                    if exe.is_file() {
                        return Some(exe);
                    }
                }
            }
            let Ok(uninstall) = root.open_subkey_with_flags(
                r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
                KEY_READ | view,
            ) else {
                continue;
            };
            for name in uninstall
                .enum_keys()
                .flatten()
                .filter(|name| name.to_ascii_lowercase().starts_with("zotero"))
            {
                if let Ok(reg) = uninstall.open_subkey(&name) {
                    if let Ok(value) = reg.get_value::<String, _>("InstallLocation") {
                        let exe = PathBuf::from(value.trim_matches('"')).join("zotero.exe");
                        if exe.is_absolute() && exe.is_file() {
                            return Some(exe);
                        }
                    }
                }
            }
        }
    }
    [
        "ProgramW6432",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "LOCALAPPDATA",
    ]
    .into_iter()
    .filter_map(env::var_os)
    .map(PathBuf::from)
    .flat_map(|base| {
        [
            base.join("Zotero/zotero.exe"),
            base.join("Programs/Zotero/zotero.exe"),
        ]
    })
    .find(|exe| exe.is_file())
}

fn session_processes() -> io::Result<Vec<u32>> {
    let mut current_session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut current_session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(windows_shell::processes_named("zotero.exe")?
        .into_iter()
        .filter(|pid| {
            let mut session = 0;
            (unsafe { ProcessIdToSessionId(*pid, &mut session) }) != 0 && session == current_session
        })
        .collect())
}

fn profiles_root() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("APPDATA")?).join("Zotero/Zotero"))
}

fn read_profiles(root: &Path) -> Vec<Profile> {
    let ini = fs::read_to_string(root.join("profiles.ini")).unwrap_or_default();
    let mut sections = Vec::new();
    for line in ini.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|name| name.strip_suffix(']'))
        {
            sections.push((name, std::collections::HashMap::new()));
        } else if let (Some((_, fields)), Some((key, value))) =
            (sections.last_mut(), line.split_once('='))
        {
            fields.insert(key.trim(), value.trim());
        }
    }
    let relative_or_absolute = |path: &str| root.join(path).canonicalize().ok();
    let install_defaults: Vec<_> = sections
        .iter()
        .filter(|(name, _)| name.starts_with("Install"))
        .filter_map(|(_, values)| relative_or_absolute(values.get("Default")?))
        .collect();
    let mut profiles: Vec<_> = sections
        .iter()
        .filter(|(name, _)| name.starts_with("Profile"))
        .filter_map(|(_, values)| {
            let raw = values.get("Path")?;
            let path = if values.get("IsRelative") == Some(&"0") {
                Path::new(raw).canonicalize().ok()?
            } else {
                relative_or_absolute(raw)?
            };
            (path.join("prefs.js").is_file() || path.join("times.json").is_file()).then(|| {
                Profile {
                    default: install_defaults.contains(&path)
                        || values.get("Default") == Some(&"1"),
                    name: values.get("Name").copied().unwrap_or(raw).to_owned(),
                    path,
                }
            })
        })
        .collect();
    profiles.sort_by_key(|profile| !profile.default);
    profiles
}

fn marker(data: &Path, processes: &[u32]) -> Option<PluginMarker> {
    let marker: PluginMarker =
        serde_json::from_slice(&fs::read(data.join("zotero-plugin.json")).ok()?).ok()?;
    processes.contains(&marker.pid).then_some(marker)
}

fn same_path(first: &Path, second: &Path) -> bool {
    first
        .canonicalize()
        .ok()
        .is_some_and(|path| second.canonicalize().ok() == Some(path))
}

fn profile_locked(profile: &Path) -> bool {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(profile.join("parent.lock"))
        .is_err_and(|error| error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
}

fn default_profile<'a>(
    profiles: &'a [Profile],
    marker: Option<&PluginMarker>,
) -> Option<&'a Profile> {
    marker
        .and_then(|marker| {
            profiles
                .iter()
                .find(|profile| same_path(&profile.path, &marker.profile))
        })
        .or_else(|| {
            profiles
                .iter()
                .find(|profile| profile_locked(&profile.path))
        })
        .or_else(|| profiles.first())
}

fn pref(profile: &Path, name: &str) -> Option<PathBuf> {
    let prefs = fs::read_to_string(profile.join("prefs.js")).ok()?;
    let prefix = format!("user_pref(\"{name}\", ");
    let value = prefs
        .lines()
        .find_map(|line| line.trim().strip_prefix(&prefix)?.strip_suffix(");"))?;
    serde_json::from_str::<String>(value)
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[derive(Deserialize)]
pub(super) struct LiveLibrary {
    pid: u32,
    pub(super) data_dir: PathBuf,
    pub(super) linked_base: Option<PathBuf>,
    pub(super) collections: Vec<SqliteColRow>,
    pub(super) items: Vec<SqliteRow>,
}

pub(super) fn live_library(data: &Path) -> Option<LiveLibrary> {
    let marker = marker(data, &session_processes().ok()?)?;
    let snapshot: LiveLibrary =
        serde_json::from_slice(&fs::read(data.join("zotero-library.json")).ok()?).ok()?;
    (snapshot.pid == marker.pid && snapshot.data_dir.is_absolute()).then_some(snapshot)
}

pub(super) fn library_dirs(data: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let home = PathBuf::from(env::var_os("USERPROFILE")?);
    let profiles = profiles_root()
        .map(|root| read_profiles(&root))
        .unwrap_or_default();
    let marker = marker(data, &session_processes().unwrap_or_default());
    let profile = default_profile(&profiles, marker.as_ref());
    let dir = profile
        .and_then(|profile| pref(&profile.path, "extensions.zotero.dataDir"))
        .filter(|dir| dir.join("zotero.sqlite").is_file())
        .unwrap_or_else(|| home.join("Zotero"));
    let linked =
        profile.and_then(|profile| pref(&profile.path, "extensions.zotero.baseAttachmentPath"));
    dir.join("zotero.sqlite").is_file().then_some((dir, linked))
}

pub(super) fn take_request(data: &Path) -> Option<ZoteroItemInfo> {
    let mut requests: Vec<_> = fs::read_dir(data.join("zotero-open"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let time = name.split_once('-')?.0.parse::<u128>().ok()?;
            (name.ends_with(".json") && entry.file_type().ok()?.is_file())
                .then(|| (time, entry.path()))
        })
        .collect();
    requests.sort_unstable();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let mut latest = None;
    for (time, path) in requests {
        if now.abs_diff(time) < 300_000 {
            if let Ok(bytes) = fs::read(&path) {
                if let Ok(item) = serde_json::from_slice::<ZoteroItemInfo>(&bytes) {
                    if Path::new(&item.path).is_file() {
                        latest = Some(item);
                    }
                }
            }
        }
        let _ = fs::remove_file(path);
    }
    latest
}

fn extension_version() -> Option<String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(BUNDLED_XPI)).ok()?;
    let manifest: Value = serde_json::from_reader(zip.by_name("manifest.json").ok()?).ok()?;
    manifest["version"].as_str().map(str::to_owned)
}

fn installed(profile: &Path) -> (bool, bool) {
    let xpi = fs::read(profile.join("extensions").join(PLUGIN_XPI_NAME)).ok();
    (xpi.is_some(), xpi.as_deref() == Some(BUNDLED_XPI))
}

fn addon_enabled(profile: &Path, version: &str) -> Option<bool> {
    let raw = fs::read(profile.join("extensions.json")).ok()?;
    let database = serde_json::from_slice::<Value>(&raw).ok()?;
    database["addons"]
        .as_array()?
        .iter()
        .find(|addon| {
            addon["id"].as_str() == Some(PLUGIN_ID) && addon["version"].as_str() == Some(version)
        })
        .map(|addon| {
            addon["active"].as_bool() == Some(true)
                && addon["userDisabled"].as_bool() != Some(true)
                && addon["appDisabled"].as_bool() != Some(true)
        })
}

pub(super) fn plugin_status(data: &Path, selected: Option<&str>) -> Value {
    let app = zotero_app();
    let profiles = profiles_root()
        .map(|root| read_profiles(&root))
        .unwrap_or_default();
    let processes = session_processes().unwrap_or_default();
    let marker = marker(data, &processes);
    let profile = choose_profile(&profiles, marker.as_ref(), selected);
    let (present, current) = profile.map(|p| installed(&p.path)).unwrap_or_default();
    let version = extension_version();
    let enabled = profile.is_some_and(|p| {
        marker.as_ref().is_some_and(|marker| {
            version.as_ref() == Some(&marker.version) && same_path(&p.path, &marker.profile)
        })
    });
    let registered = profile
        .zip(version.as_deref())
        .and_then(|(p, version)| addon_enabled(&p.path, version));
    let bridge_url = fs::read(data.join("bridge.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| v["url"].as_str().map(str::to_owned));
    json!({
        "platform": "windows",
        "zotero_installed": app.is_some(),
        "zotero_app": app,
        "zotero_running": !processes.is_empty(),
        "profiles": profiles.iter().map(|p| json!({ "name": p.name, "path": p.path })).collect::<Vec<_>>(),
        "selected_profile": profile.map(|p| &p.path),
        "profile_count": profiles.len(),
        "plugin_installed": present,
        "up_to_date": current,
        "plugin_enabled": enabled,
        "plugin_recognized": current && registered.is_some(),
        "plugin_configured": current && registered == Some(true),
        "plugin_id": PLUGIN_ID,
        "bridge_url": bridge_url,
    })
}

fn choose_profile<'a>(
    profiles: &'a [Profile],
    marker: Option<&PluginMarker>,
    selected: Option<&str>,
) -> Option<&'a Profile> {
    if let Some(path) = selected {
        profiles.iter().find(|p| p.path == Path::new(path))
    } else {
        default_profile(profiles, marker)
    }
}

fn wait_until(mut ready: impl FnMut() -> bool, seconds: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !ready() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(200));
    }
    true
}

pub(super) fn configure_plugin(
    data: &Path,
    selected: Option<&str>,
    install: bool,
) -> Result<Value, String> {
    let _install_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(data.join("zotero-install.lock"))
        .map_err(|e| e.to_string())?;
    _install_lock
        .try_lock()
        .map_err(|_| "Zotero 插件配置正在进行。")?;
    let exe = zotero_app().ok_or("未在本机找到 Zotero，请先安装 Zotero。")?;
    let root = profiles_root().ok_or("未找到当前用户的 Zotero 配置目录。")?;
    let mut profiles = read_profiles(&root);
    if profiles.is_empty() && install && selected.is_none() {
        Command::new(&exe)
            .spawn()
            .map_err(|e| format!("无法启动 Zotero：{e}"))?;
        wait_until(
            || {
                profiles = read_profiles(&root);
                !profiles.is_empty()
            },
            20,
        );
    }
    let processes = session_processes().map_err(|e| format!("无法检查 Zotero 运行状态：{e}"))?;
    let marker = marker(data, &processes);
    let profile = choose_profile(&profiles, marker.as_ref(), selected)
        .ok_or("未找到所选 Zotero 配置。请打开 Zotero 一次并刷新后重试。")?;
    let extensions = profile.path.join("extensions");
    let xpi = extensions.join(PLUGIN_XPI_NAME);
    let current = installed(&profile.path).1;
    let version = extension_version();
    let registered = current
        && version
            .as_deref()
            .and_then(|version| addon_enabled(&profile.path, version))
            .is_some();
    let running_plugin = marker.as_ref().filter(|m| {
        current && version.as_ref() == Some(&m.version) && same_path(&m.profile, &profile.path)
    });
    if install && (running_plugin.is_some() || registered && profile_locked(&profile.path)) {
        if let Some(marker) = running_plugin {
            windows_shell::activate(marker.pid);
        } else {
            let _ = processes.iter().copied().any(windows_shell::activate);
        }
        return Ok(json!({ "ok": true, "status": plugin_status(data, selected) }));
    }
    if !processes.is_empty() {
        for pid in processes {
            if windows_shell::process_exe(pid).is_some_and(|actual| same_path(&actual, &exe)) {
                windows_shell::close_windows(pid);
            }
        }
        if !wait_until(
            || session_processes().is_ok_and(|processes| processes.is_empty()),
            15,
        ) {
            return Err("请在 Zotero 中保存工作并退出，然后重试。".into());
        }
    }

    if install && !registered {
        fs::create_dir_all(&extensions).map_err(|e| format!("无法创建 Zotero 扩展目录：{e}"))?;
        let mut pending =
            tempfile::NamedTempFile::new_in(&extensions).map_err(|e| e.to_string())?;
        pending
            .write_all(BUNDLED_XPI)
            .and_then(|_| pending.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        pending
            .persist(&xpi)
            .map_err(|e| format!("无法安装插件文件：{e}"))?;
    } else if !install {
        if let Err(error) = fs::remove_file(&xpi) {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(format!("无法卸载 Zotero 插件：{error}"));
            }
        }
    }
    if !install || !registered {
        // Zotero caches detected add-ons between launches. Rebuild that
        // cache so it discovers this XPI while keeping its enablement policy.
        if let Err(error) = fs::remove_file(profile.path.join("addonStartup.json.lz4")) {
            if error.kind() != io::ErrorKind::NotFound {
                return Err(format!("无法刷新 Zotero 扩展缓存：{error}"));
            }
        }
    }
    match fs::remove_file(data.join("zotero-plugin.json")) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("无法刷新 Zotero 插件状态：{e}")),
    }
    let startup_path = dunce_profile_path(&profile.path);
    Command::new(exe)
        .arg("-profile")
        .arg(startup_path)
        .spawn()
        .map_err(|e| format!("无法重新打开 Zotero：{e}"))?;
    if install {
        wait_until(
            || {
                let status = plugin_status(data, selected);
                status["plugin_enabled"].as_bool() == Some(true)
                    || (status["plugin_recognized"].as_bool() == Some(true)
                        && status["plugin_configured"].as_bool() == Some(false))
            },
            12,
        );
    }
    Ok(json!({ "ok": true, "status": plugin_status(data, selected) }))
}

// Gecko's profile command line expects an ordinary absolute Win32 path.
fn dunce_profile_path(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return path.to_owned();
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(letter) => {
            let drive = format!("{}:\\", char::from(letter));
            Path::new(&drive).join(path.components().skip(2).collect::<PathBuf>())
        }
        Prefix::VerbatimUNC(server, share) => {
            let mut unc = std::ffi::OsString::from("\\\\");
            unc.push(server);
            unc.push("\\");
            unc.push(share);
            PathBuf::from(unc).join(path.components().skip(2).collect::<PathBuf>())
        }
        _ => path.to_owned(),
    }
}
