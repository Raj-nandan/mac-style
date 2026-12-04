use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{w, BSTR, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GENERIC_READ, HWND, LPARAM,
    RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::Networking::WinInet::{InternetGetConnectedState, INTERNET_CONNECTION};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_B,
    VK_LWIN, VK_RETURN, VK_TAB,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, SHGetPropertyStoreForWindow, PROPERTYKEY,
};
use windows::Win32::UI::Shell::{
    DragFinish, DragQueryFileW, FOLDERID_Downloads, IShellItemImageFactory,
    SHCreateItemFromParsingName, SHEmptyRecycleBinW, SHGetFileInfoW, SHGetImageList,
    SHGetKnownFolderPath, SHQueryRecycleBinW, ShellExecuteW, HDROP, KNOWN_FOLDER_FLAG, SHFILEINFOW,
    SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SYSICONINDEX, SHIL_EXTRALARGE, SHQUERYRBINFO, SIIGBF,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumChildWindows, EnumWindows, GetClassLongPtrW, GetClassNameW,
    GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SendMessageTimeoutW, SetForegroundWindow,
    ShowWindow, GCLP_HICON, GCLP_HICONSM, GWL_EXSTYLE, GW_OWNER, HICON, ICON_BIG, ICON_SMALL2,
    SMTO_ABORTIFHUNG, SW_RESTORE, SW_SHOWNORMAL, WM_GETICON, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};

pub(crate) const ICON_PX: u32 = 128;
const REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const PINS_SCHEMA_HEADER: &str = "# dock-pins-v2";
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_LOG_LINES: usize = 250;

const PKEY_APPUSERMODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

#[derive(Debug, Clone)]
pub struct DockIconPixels {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra_premultiplied: Arc<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct DockAppItem {
    pub key: String,
    pub label: String,
    pub exe_path: Option<PathBuf>,
    pub shell_target: Option<String>,
    pub pinned: bool,
    pub hwnds: Vec<HWND>,
    pub active: bool,
    pub icon: Option<DockIconPixels>,
}

struct EnumCollector {
    skip_hwnds: [HWND; 2],
    self_pid: u32,
    windows: Vec<LiveWindow>,
}

struct LiveWindow {
    hwnd: HWND,
    pid: u32,
    title: String,
    exe_path: Option<PathBuf>,
    aumid: Option<String>,
    shell_target: Option<String>,
    exe_key: String,
    resolve_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HiddenTrayApp {
    pub label: String,
    pub exe_path: Option<PathBuf>,
    pub hwnd: Option<HWND>,
    pub icon: Option<DockIconPixels>,
    pub is_self: bool,
}

struct IconRequest {
    key: String,
    shell_target: Option<String>,
    exe_path: Option<PathBuf>,
    aumid: Option<String>,
    hwnd_raw: isize,
    title: String,
    pid: u32,
}

struct IconResult {
    key: String,
    pixels: Option<Arc<Vec<u8>>>,
    source: &'static str,
    error: Option<String>,
    diag_line: String,
}

struct IconLogger {
    path: Option<PathBuf>,
    lines: VecDeque<String>,
}

impl IconLogger {
    fn new() -> Self {
        let path = log_file_path();
        if let Some(ref p) = path {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(p, "=== MacStyle Dock Icon Diagnostic Log ===\n");
        }
        Self {
            path,
            lines: VecDeque::with_capacity(MAX_LOG_LINES),
        }
    }

    fn log(&mut self, line: String) {
        if self.lines.len() >= MAX_LOG_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line.clone());
        if let Some(ref p) = self.path {
            if self.lines.len() >= MAX_LOG_LINES {
                let joined = self.lines.iter().cloned().collect::<Vec<_>>().join("\n");
                let _ = fs::write(p, format!("{joined}\n"));
            } else if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

/// Manages pinned dock apps, live running windows, and off-thread 128x128 app icons.
pub struct DockApps {
    pinned_paths: Vec<PathBuf>,
    pub items: Vec<DockAppItem>,
    icon_cache: HashMap<String, DockIconPixels>,
    cache_order: VecDeque<String>,
    in_flight: HashSet<String>,
    logged_keys: HashSet<String>,
    next_icon_id: u64,
    req_tx: Option<Sender<IconRequest>>,
    res_rx: Receiver<IconResult>,
    worker: Option<JoinHandle<()>>,
    logger: Arc<Mutex<IconLogger>>,
    last_refresh_at: Instant,
    skip_hwnds: [HWND; 2],
    pub recycle_bin_nonempty: bool,
    pub network_connected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockActivateOutcome {
    None,
    Launched,
    MinimizeWindow(HWND),
    RestoreWindow(HWND),
}

impl DockApps {
    pub fn new(notch_hwnd: HWND, dock_hwnd: HWND, now: Instant) -> Self {
        let pinned_paths = load_or_seed_pins();
        let logger = Arc::new(Mutex::new(IconLogger::new()));
        let (req_tx, req_rx) = mpsc::channel::<IconRequest>();
        let (res_tx, res_rx) = mpsc::channel::<IconResult>();
        let worker_logger = Arc::clone(&logger);

        let worker = thread::Builder::new()
            .name("dock-icon-worker".into())
            .spawn(move || icon_worker_loop(req_rx, res_tx, worker_logger))
            .ok();

        let mut mgr = Self {
            pinned_paths,
            items: Vec::new(),
            icon_cache: HashMap::new(),
            cache_order: VecDeque::new(),
            in_flight: HashSet::new(),
            logged_keys: HashSet::new(),
            next_icon_id: 1,
            req_tx: Some(req_tx),
            res_rx,
            worker,
            logger,
            last_refresh_at: now - REFRESH_INTERVAL,
            skip_hwnds: [notch_hwnd, dock_hwnd],
            recycle_bin_nonempty: false,
            network_connected: true,
        };
        mgr.refresh_now(now);
        // Pre-warm hidden tray icons so opening '^' shows real icons immediately.
        let _ = mgr.collect_hidden_tray_apps();
        mgr
    }

    pub fn poll(&mut self, now: Instant) -> bool {
        let mut changed = self.drain_icon_results();
        if now.saturating_duration_since(self.last_refresh_at) >= REFRESH_INTERVAL {
            self.refresh_now(now);
            changed = true;
        }
        changed
    }

    fn drain_icon_results(&mut self) -> bool {
        let mut updated = false;
        while let Ok(res) = self.res_rx.try_recv() {
            self.in_flight.remove(&res.key);
            if let Ok(mut log) = self.logger.lock() {
                log.log(res.diag_line);
            }
            if let Some(bytes) = res.pixels {
                let id = self.next_icon_id;
                self.next_icon_id = self.next_icon_id.wrapping_add(1).max(1);
                let icon = DockIconPixels {
                    id,
                    width: ICON_PX,
                    height: ICON_PX,
                    bgra_premultiplied: bytes,
                };
                self.insert_cached_icon(res.key.clone(), icon.clone());
                updated = true;
                for item in &mut self.items {
                    if item.key == res.key {
                        item.icon = Some(icon.clone());
                    }
                }
            } else if let Some(err) = res.error {
                let _ = (res.source, err);
            }
        }
        updated
    }

    pub fn refresh_now(&mut self, now: Instant) {
        self.last_refresh_at = now;
        let _ = self.drain_icon_results();
        self.recycle_bin_nonempty = query_recycle_bin_nonempty();
        self.network_connected = query_network_connected();

        let live = enumerate_live_windows(self.skip_hwnds);
        let fg = unsafe { GetForegroundWindow() };

        struct GroupedWin {
            key: String,
            pid: u32,
            exe_path: Option<PathBuf>,
            aumid: Option<String>,
            shell_target: Option<String>,
            title: String,
            hwnds: Vec<HWND>,
            active: bool,
            resolve_error: Option<String>,
        }

        let mut grouped: Vec<GroupedWin> = Vec::new();
        for w in live {
            let is_fg = w.hwnd == fg;
            if let Some(existing) = grouped.iter_mut().find(|g| g.key == w.exe_key) {
                existing.hwnds.push(w.hwnd);
                if is_fg {
                    existing.active = true;
                }
                if existing.shell_target.is_none() {
                    existing.shell_target = w.shell_target;
                }
                if existing.aumid.is_none() {
                    existing.aumid = w.aumid;
                }
            } else {
                grouped.push(GroupedWin {
                    key: w.exe_key,
                    pid: w.pid,
                    exe_path: w.exe_path,
                    aumid: w.aumid,
                    shell_target: w.shell_target,
                    title: w.title,
                    hwnds: vec![w.hwnd],
                    active: is_fg,
                    resolve_error: w.resolve_error,
                });
            }
        }

        let mut next_items = Vec::new();
        let mut consumed_keys: Vec<String> = Vec::new();

        let pinned = self.pinned_paths.clone();
        for pin_path in &pinned {
            let key = normalize_key(pin_path);
            let label = display_name_for_path(pin_path);
            let mut hwnds = Vec::new();
            let mut active = false;
            let mut shell_target = Some(pin_path.to_string_lossy().to_string());
            let mut aumid = None;
            let mut pid = 0u32;

            if let Some(g) = grouped.iter().find(|g| g.key == key) {
                hwnds = g.hwnds.clone();
                active = g.active;
                pid = g.pid;
                if g.shell_target.is_some() {
                    shell_target = g.shell_target.clone();
                }
                aumid = g.aumid.clone();
                consumed_keys.push(key.clone());
            }

            let first_hwnd = hwnds.first().copied();
            let icon = self.lookup_or_queue_icon(
                &key,
                shell_target.clone(),
                Some(pin_path.clone()),
                aumid,
                first_hwnd,
                label.clone(),
                pid,
                None,
            );

            next_items.push(DockAppItem {
                key,
                label,
                exe_path: Some(pin_path.clone()),
                shell_target,
                pinned: true,
                hwnds,
                active,
                icon,
            });
        }

        for g in grouped {
            if consumed_keys.contains(&g.key) {
                continue;
            }
            let first_hwnd = g.hwnds.first().copied();
            let label = match g.exe_path.as_deref() {
                Some(p) if !is_app_frame_host(p) => display_name_for_path(p),
                _ => {
                    if let Some(ref a) = g.aumid {
                        let _ = a;
                    }
                    g.title.chars().take(24).collect()
                }
            };
            let icon = self.lookup_or_queue_icon(
                &g.key,
                g.shell_target.clone(),
                g.exe_path.clone(),
                g.aumid,
                first_hwnd,
                g.title.clone(),
                g.pid,
                g.resolve_error,
            );
            next_items.push(DockAppItem {
                key: g.key,
                label,
                exe_path: g.exe_path,
                shell_target: g.shell_target,
                pinned: false,
                hwnds: g.hwnds,
                active: g.active,
                icon,
            });
        }

        self.items = next_items;
        self.prune_icon_cache();
    }

    #[allow(clippy::too_many_arguments)]
    fn lookup_or_queue_icon(
        &mut self,
        key: &str,
        shell_target: Option<String>,
        exe_path: Option<PathBuf>,
        aumid: Option<String>,
        hwnd: Option<HWND>,
        title: String,
        pid: u32,
        resolve_error: Option<String>,
    ) -> Option<DockIconPixels> {
        if let Some(cached) = self.icon_cache.get(key) {
            return Some(cached.clone());
        }
        if !self.in_flight.contains(key) && !self.logged_keys.contains(key) {
            self.in_flight.insert(key.to_string());
            self.logged_keys.insert(key.to_string());
            if let Some(err) = resolve_error {
                if let Ok(mut log) = self.logger.lock() {
                    log.log(format!(
                        "[window] pid={pid} title={title:?} exe={} aumid={} path_err={err}",
                        exe_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "<none>".into()),
                        aumid.as_deref().unwrap_or("<none>"),
                    ));
                }
            }
            if let Some(tx) = &self.req_tx {
                let _ = tx.send(IconRequest {
                    key: key.to_string(),
                    shell_target,
                    exe_path,
                    aumid,
                    hwnd_raw: hwnd.map(|h| h.0 as isize).unwrap_or(0),
                    title,
                    pid,
                });
            }
        }
        None
    }

    fn insert_cached_icon(&mut self, key: String, icon: DockIconPixels) {
        self.icon_cache.insert(key.clone(), icon);
        self.cache_order.retain(|k| k != &key);
        self.cache_order.push_back(key);
    }

    fn prune_icon_cache(&mut self) {
        if self.icon_cache.len() <= MAX_CACHE_ENTRIES {
            return;
        }
        let active_keys: HashSet<String> = self
            .items
            .iter()
            .map(|i| i.key.clone())
            .chain(self.pinned_paths.iter().map(|p| normalize_key(p)))
            .collect();

        while self.icon_cache.len() > MAX_CACHE_ENTRIES {
            let Some(oldest) = self.cache_order.pop_front() else {
                break;
            };
            if active_keys.contains(&oldest) {
                self.cache_order.push_back(oldest);
                if self.cache_order.len() <= active_keys.len() {
                    break;
                }
            } else {
                self.icon_cache.remove(&oldest);
                self.logged_keys.remove(&oldest);
            }
        }
    }

    pub fn pinned_count(&self) -> usize {
        self.pinned_paths.len()
    }

    pub fn activate_or_launch(&self, index: usize) -> DockActivateOutcome {
        let Some(item) = self.items.get(index) else {
            return DockActivateOutcome::None;
        };

        if !item.hwnds.is_empty() {
            let fg = unsafe { GetForegroundWindow() };
            if item.hwnds.contains(&fg) {
                return DockActivateOutcome::MinimizeWindow(fg);
            }
            let target = item.hwnds[0];
            let is_minimized = unsafe { IsIconic(target).as_bool() };
            if is_minimized {
                return DockActivateOutcome::RestoreWindow(target);
            }
            let focused = unsafe { SetForegroundWindow(target).as_bool() };
            if !focused {
                self.relaunch_item(item);
            }
            return DockActivateOutcome::None;
        }

        if self.relaunch_item(item) {
            return DockActivateOutcome::Launched;
        }
        DockActivateOutcome::None
    }

    pub fn fallback_reopen_for_hwnd(&self, hwnd: HWND) -> bool {
        if let Some(item) = self.items.iter().find(|i| i.hwnds.contains(&hwnd)) {
            return self.relaunch_item(item);
        }
        false
    }

    fn relaunch_item(&self, item: &DockAppItem) -> bool {
        if let Some(target) = &item.shell_target {
            launch_target(target);
            return true;
        }
        if let Some(path) = &item.exe_path {
            launch_path(path);
            return true;
        }
        false
    }

    pub fn accept_drop(&mut self, hdrop: HDROP, now: Instant) -> usize {
        let mut added = 0usize;
        unsafe {
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let needed = DragQueryFileW(hdrop, i, None);
                if needed == 0 {
                    continue;
                }
                let mut buf = vec![0u16; needed as usize + 1];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if copied > 0 {
                    let path = PathBuf::from(String::from_utf16_lossy(&buf[..copied as usize]));
                    if self.pin_path(path) {
                        added += 1;
                    }
                }
            }
            DragFinish(hdrop);
        }
        if added > 0 {
            self.refresh_now(now);
        }
        added
    }

    pub fn pin_path(&mut self, path: PathBuf) -> bool {
        let key = normalize_key(&path);
        if self.pinned_paths.iter().any(|p| normalize_key(p) == key) {
            return false;
        }
        self.pinned_paths.push(path);
        save_pins(&self.pinned_paths);
        true
    }

    pub fn toggle_pin_for_item(&mut self, index: usize, now: Instant) {
        let Some(item) = self.items.get(index) else {
            return;
        };
        if item.pinned {
            let key = item.key.clone();
            self.pinned_paths.retain(|p| normalize_key(p) != key);
            save_pins(&self.pinned_paths);
            self.refresh_now(now);
        } else if let Some(path) = item.exe_path.clone() {
            if self.pin_path(path) {
                self.refresh_now(now);
            }
        }
    }

    pub fn pin_item_at(&mut self, index: usize, now: Instant) -> Option<usize> {
        let item = self.items.get(index)?.clone();
        if item.pinned {
            return Some(index);
        }
        let path = item.exe_path?;
        if !self.pin_path(path) {
            return None;
        }
        self.refresh_now(now);
        self.items
            .iter()
            .position(|it| it.pinned && it.key == item.key)
    }

    pub fn reorder_pin(&mut self, from_idx: usize, to_idx: usize, now: Instant) {
        if from_idx == to_idx
            || from_idx >= self.pinned_paths.len()
            || to_idx >= self.pinned_paths.len()
        {
            return;
        }
        let item = self.pinned_paths.remove(from_idx);
        self.pinned_paths.insert(to_idx, item);
        save_pins(&self.pinned_paths);
        self.refresh_now(now);
    }

    /// Collects only currently running apps configured in Windows' "Show hidden icons"
    /// overflow (`HKCU\Control Panel\NotifyIconSettings` where `IsPromoted != 1`),
    /// never including unrelated background processes or showing the Windows taskbar.
    pub fn collect_hidden_tray_apps(&mut self) -> Vec<HiddenTrayApp> {
        let mut results: Vec<HiddenTrayApp> = Vec::new();
        let mut seen_keys: HashSet<String> = HashSet::new();
        let self_pid = unsafe { GetCurrentProcessId() };
        let hidden_registry = read_hidden_tray_registry_exes();

        // Map running PID -> (exe_path, normalized_path) and collect any top-level/tool HWNDs by PID.
        let mut pid_hwnd: HashMap<u32, HWND> = HashMap::new();
        unsafe extern "system" fn hwnd_by_pid_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let map = &mut *(lparam.0 as *mut HashMap<u32, HWND>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 {
                map.entry(pid).or_insert(hwnd);
            }
            true.into()
        }
        unsafe {
            let _ = EnumWindows(
                Some(hwnd_by_pid_cb),
                LPARAM(&mut pid_hwnd as *mut HashMap<u32, HWND> as isize),
            );
        }

        // Always include Mac Style itself if not promoted, using its custom Notch-with-eyes tray icon.
        if let Ok(self_exe) = std::env::current_exe() {
            let self_key = normalize_key(&self_exe);
            let _ = self_pid;
            if hidden_registry
                .get(&self_key)
                .map(|promoted| !*promoted)
                .unwrap_or(true)
            {
                seen_keys.insert(self_key.clone());
                let tray_key = "self:mac-style-tray";
                let icon = if let Some(cached) = self.icon_cache.get(tray_key) {
                    Some(cached.clone())
                } else {
                    let pixels = crate::system::tray::render_notch_tray_pbgra(ICON_PX);
                    let id = self.next_icon_id;
                    self.next_icon_id += 1;
                    let built = DockIconPixels {
                        id,
                        width: ICON_PX,
                        height: ICON_PX,
                        bgra_premultiplied: Arc::new(pixels),
                    };
                    self.insert_cached_icon(tray_key.to_string(), built.clone());
                    Some(built)
                };
                results.push(HiddenTrayApp {
                    label: "Mac Style".into(),
                    exe_path: Some(self_exe),
                    hwnd: None,
                    icon,
                    is_self: true,
                });
            }
        }

        // Scan running processes and include ONLY those matching hidden NotifyIconSettings entries.
        unsafe {
            if let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                let mut pe = PROCESSENTRY32W {
                    dwSize: size_of::<PROCESSENTRY32W>() as u32,
                    ..Default::default()
                };
                if Process32FirstW(snap, &mut pe).is_ok() {
                    loop {
                        if pe.th32ProcessID > 4 && pe.th32ProcessID != self_pid {
                            if let Ok(path) = query_pid_exe_path(pe.th32ProcessID) {
                                let norm = normalize_key(&path);
                                let fname = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .map(|s| s.to_ascii_lowercase())
                                    .unwrap_or_default();
                                if fname == "explorer.exe" || fname == "applicationframehost.exe" {
                                    if Process32NextW(snap, &mut pe).is_err() {
                                        break;
                                    }
                                    continue;
                                }

                                let is_hidden_tray = hidden_registry
                                    .get(&norm)
                                    .map(|promoted| !*promoted)
                                    .unwrap_or(false);

                                if is_hidden_tray && !seen_keys.contains(&norm) {
                                    seen_keys.insert(norm.clone());
                                    let aumid = if is_packaged_windowsapp_path(&path) {
                                        query_pid_aumid(pe.th32ProcessID)
                                    } else {
                                        None
                                    };
                                    let shell_target = aumid
                                        .as_deref()
                                        .map(format_apps_folder_target)
                                        .unwrap_or_else(|| path.to_string_lossy().to_string());
                                    let icon_key = aumid
                                        .as_deref()
                                        .map(|a| format!("aumid:{}", a.to_ascii_lowercase()))
                                        .unwrap_or_else(|| norm.clone());
                                    let label = display_name_for_path(&path);
                                    let hwnd = pid_hwnd.get(&pe.th32ProcessID).copied();
                                    let icon = self.lookup_or_queue_icon(
                                        &icon_key,
                                        Some(shell_target),
                                        Some(path.clone()),
                                        aumid,
                                        hwnd,
                                        label.clone(),
                                        pe.th32ProcessID,
                                        None,
                                    );
                                    results.push(HiddenTrayApp {
                                        label,
                                        exe_path: Some(path),
                                        hwnd,
                                        icon,
                                        is_self: false,
                                    });
                                    if results.len() >= 16 {
                                        break;
                                    }
                                }
                            }
                        }
                        if Process32NextW(snap, &mut pe).is_err() {
                            break;
                        }
                    }
                }
                let _ = CloseHandle(snap);
            }
        }

        results
    }
}

/// Reads `HKCU\Control Panel\NotifyIconSettings` and returns normalized exe paths mapped to
/// whether `IsPromoted == 1` (`false` => lives inside Windows' Show hidden icons overflow).
fn read_hidden_tray_registry_exes() -> HashMap<String, bool> {
    let mut map = HashMap::new();
    let known = known_folder_replacements();
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\NotifyIconSettings"),
            0,
            KEY_READ,
            &mut root,
        ) != ERROR_SUCCESS
        {
            return map;
        }

        let mut idx = 0u32;
        loop {
            let mut name_buf = [0u16; 128];
            let mut name_len = name_buf.len() as u32;
            let err = RegEnumKeyExW(
                root,
                idx,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            );
            if err != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let sub_wide = &name_buf[..name_len as usize];
            let mut sub_z = Vec::with_capacity(sub_wide.len() + 1);
            sub_z.extend_from_slice(sub_wide);
            sub_z.push(0);

            let mut sub = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(sub_z.as_ptr()), 0, KEY_READ, &mut sub) != ERROR_SUCCESS {
                continue;
            }
            if let Some(raw_exe) = read_reg_string(sub, w!("ExecutablePath")) {
                let expanded = expand_known_folder_prefix(&raw_exe, &known);
                let promoted = read_reg_dword(sub, w!("IsPromoted")).unwrap_or(0) == 1;
                map.entry(expanded)
                    .and_modify(|prev| *prev = *prev || promoted)
                    .or_insert(promoted);
            }
            let _ = RegCloseKey(sub);
        }

        let _ = RegCloseKey(root);
    }
    map
}

fn known_folder_replacements() -> Vec<(&'static str, String)> {
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let pf86 =
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let roaming = std::env::var("APPDATA").unwrap_or_default();

    let mut pairs = vec![
        ("{6d809377-6af0-444b-8957-a3773f02200e}", pf),
        ("{7c5a40ef-a0fb-4bfc-874a-c0f2e0b9fa8e}", pf86),
        (
            "{1ac14e77-02e7-4e5d-b744-2eb1ae5198b7}",
            format!(r"{sys_root}\System32"),
        ),
        (
            "{d65231b0-b2f1-4857-a4ce-a8e7c6ea7d27}",
            format!(r"{sys_root}\SysWOW64"),
        ),
        ("{f38bf404-1d43-42f2-9305-67de0b28fc23}", sys_root),
    ];
    if !local.is_empty() {
        pairs.push(("{f1b32785-6fba-4fcf-9d55-7b8e7f157091}", local));
    }
    if !roaming.is_empty() {
        pairs.push(("{3eb685db-65f9-4cf6-a03a-e3ef65729f3d}", roaming));
    }
    pairs
}

pub(crate) fn expand_known_folder_prefix(raw: &str, known: &[(&str, String)]) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    for (guid, replacement) in known {
        if let Some(rest) = lower.strip_prefix(guid) {
            return format!("{}{}", replacement.to_ascii_lowercase(), rest);
        }
    }
    lower
}

unsafe fn read_reg_string(hkey: HKEY, name: PCWSTR) -> Option<String> {
    let mut ty = REG_VALUE_TYPE(0);
    let mut byte_len = 0u32;
    if RegQueryValueExW(hkey, name, None, Some(&mut ty), None, Some(&mut byte_len)) != ERROR_SUCCESS
        || byte_len < 2
        || (ty != REG_SZ && ty != REG_EXPAND_SZ)
    {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
    if RegQueryValueExW(
        hkey,
        name,
        None,
        Some(&mut ty),
        Some(buf.as_mut_ptr() as *mut u8),
        Some(&mut byte_len),
    ) != ERROR_SUCCESS
    {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

unsafe fn read_reg_dword(hkey: HKEY, name: PCWSTR) -> Option<u32> {
    let mut ty = REG_VALUE_TYPE(0);
    let mut val = 0u32;
    let mut size = size_of::<u32>() as u32;
    if RegQueryValueExW(
        hkey,
        name,
        None,
        Some(&mut ty),
        Some(&mut val as *mut u32 as *mut u8),
        Some(&mut size),
    ) == ERROR_SUCCESS
        && ty == REG_DWORD
        && size == size_of::<u32>() as u32
    {
        Some(val)
    } else {
        None
    }
}

impl Drop for DockApps {
    fn drop(&mut self) {
        // Closing sender wakes worker loop so it calls CoUninitialize cleanly before exit.
        let _ = self.req_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn icon_worker_loop(
    req_rx: Receiver<IconRequest>,
    res_tx: Sender<IconResult>,
    _logger: Arc<Mutex<IconLogger>>,
) {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let wic: Option<IWICImagingFactory> =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok();

        while let Ok(req) = req_rx.recv() {
            let res = extract_icon_for_request(wic.as_ref(), &req);
            if res_tx.send(res).is_err() {
                break;
            }
        }

        if com_ok {
            CoUninitialize();
        }
    }
}

fn extract_icon_for_request(wic: Option<&IWICImagingFactory>, req: &IconRequest) -> IconResult {
    let mut errors: Vec<String> = Vec::new();
    let exe_str = req
        .exe_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<none>".into());
    let aumid_str = req.aumid.as_deref().unwrap_or("<none>");

    // 1. Optional PNG override from %LOCALAPPDATA%\MacStyle\icons\<exe_name>.png.
    if let Some(wic) = wic {
        if let Some(override_path) = find_override_png(req.exe_path.as_deref(), req.aumid.as_deref()) {
            match decode_png_override(wic, &override_path) {
                Ok(pixels) => {
                    return IconResult {
                        key: req.key.clone(),
                        pixels: Some(Arc::new(pixels)),
                        source: "override_png",
                        error: None,
                        diag_line: format!(
                            "[icon] pid={} title={:?} exe={} aumid={} src=override_png path={}",
                            req.pid,
                            req.title,
                            exe_str,
                            aumid_str,
                            override_path.display()
                        ),
                    };
                }
                Err(e) => errors.push(format!("override_png({}): {e}", override_path.display())),
            }
        }
    }

    // 1.5. Original procedural Mac-inspired squircle icon for built-in Windows apps.
    if let Some(pixels) = crate::dock::mac_icons::render_builtin_app_icon_128(
        req.exe_path.as_deref(),
        req.aumid.as_deref(),
    ) {
        return IconResult {
            key: req.key.clone(),
            pixels: Some(Arc::new(pixels)),
            source: "mac_procedural",
            error: None,
            diag_line: format!(
                "[icon] pid={} title={:?} exe={} aumid={} src=mac_procedural",
                req.pid, req.title, exe_str, aumid_str
            ),
        };
    }

    // 2. IShellItemImageFactory::GetImage (128x128, SIIGBF_ICONONLY) on shell:AppsFolder\<AUMID> or exe path.
    let mut targets: Vec<String> = Vec::new();
    if let Some(st) = &req.shell_target {
        targets.push(st.clone());
    }
    if let Some(p) = &req.exe_path {
        if !is_app_frame_host(p) {
            let ps = p.to_string_lossy().to_string();
            if !targets.iter().any(|t| t.eq_ignore_ascii_case(&ps)) {
                targets.push(ps);
            }
        }
    }

    for target in &targets {
        match extract_shell_item_pbgra_128(target) {
            Ok(pixels) => {
                let src = if target.starts_with("shell:AppsFolder\\") {
                    "appsfolder_aumid"
                } else {
                    "shell_image_factory"
                };
                return IconResult {
                    key: req.key.clone(),
                    pixels: Some(Arc::new(pixels)),
                    source: src,
                    error: None,
                    diag_line: format!(
                        "[icon] pid={} title={:?} exe={} aumid={} src={src} target={target}",
                        req.pid, req.title, exe_str, aumid_str
                    ),
                };
            }
            Err(e) => errors.push(format!("GetImage({target}): {e}")),
        }
    }

    // 3. Fallback HICON extraction via Shell image list / file info / live HWND.
    if let Some(wic) = wic {
        if let Some(p) = &req.exe_path {
            if !is_app_frame_host(p) {
                if let Some(hicon) = get_extralarge_hicon(p).or_else(|| get_file_hicon(p)) {
                    let decoded = decode_hicon_pbgra(wic, hicon);
                    unsafe {
                        let _ = DestroyIcon(hicon);
                    }
                    match decoded {
                        Ok(pixels) => {
                            return IconResult {
                                key: req.key.clone(),
                                pixels: Some(Arc::new(pixels)),
                                source: "fallback_file_hicon",
                                error: None,
                                diag_line: format!(
                                    "[icon] pid={} title={:?} exe={} aumid={} src=fallback_file_hicon prior={}",
                                    req.pid,
                                    req.title,
                                    exe_str,
                                    aumid_str,
                                    errors.join("; ")
                                ),
                            };
                        }
                        Err(e) => errors.push(format!("file_hicon: {e}")),
                    }
                }
            }
        }

        if req.hwnd_raw != 0 {
            let hwnd = HWND(req.hwnd_raw as *mut c_void);
            if let Some(hicon) = get_window_hicon(hwnd) {
                match decode_hicon_pbgra(wic, hicon) {
                    Ok(pixels) => {
                        return IconResult {
                            key: req.key.clone(),
                            pixels: Some(Arc::new(pixels)),
                            source: "fallback_hwnd_hicon",
                            error: None,
                            diag_line: format!(
                                "[icon] pid={} title={:?} exe={} aumid={} src=fallback_hwnd_hicon prior={}",
                                req.pid,
                                req.title,
                                exe_str,
                                aumid_str,
                                errors.join("; ")
                            ),
                        };
                    }
                    Err(e) => errors.push(format!("hwnd_hicon: {e}")),
                }
            } else {
                errors.push("hwnd_hicon: none".into());
            }
        }
    } else {
        errors.push("WIC factory unavailable".into());
    }

    let err_summary = if errors.is_empty() {
        "no icon source available".to_string()
    } else {
        errors.join("; ")
    };

    IconResult {
        key: req.key.clone(),
        pixels: None,
        source: "placeholder",
        error: Some(err_summary.clone()),
        diag_line: format!(
            "[icon-ERR] pid={} title={:?} exe={} aumid={} src=placeholder err={}",
            req.pid, req.title, exe_str, aumid_str, err_summary
        ),
    }
}

pub fn activate_hidden_tray_app(app: &HiddenTrayApp) {
    if let Some(hwnd) = app.hwnd {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    if let Some(path) = &app.exe_path {
        launch_path(path);
    }
}

pub fn open_start_menu() {
    send_key_combo(&[VK_LWIN]);
}

pub fn open_task_view() {
    send_key_combo(&[VK_LWIN, VK_TAB]);
}

pub fn trigger_tray_overflow_shortcut() {
    send_key_combo(&[VK_LWIN, VK_B]);
    thread::sleep(Duration::from_millis(35));
    send_key_combo(&[VK_RETURN]);
}

pub fn open_wifi_flyout() {
    open_shell_uri(w!("ms-availablenetworks:"));
}

pub fn open_wifi_settings() {
    open_shell_uri(w!("ms-settings:network-wifi"));
}

pub fn open_bluetooth_flyout() {
    open_shell_uri(w!("ms-actioncenter:controlcenter/bluetooth"));
}

pub fn open_bluetooth_settings() {
    open_shell_uri(w!("ms-settings:bluetooth"));
}

pub fn open_volume_mixer() {
    open_shell_uri(w!("ms-settings:apps-volume"));
}

pub fn open_display_settings() {
    open_shell_uri(w!("ms-settings:display"));
}

pub fn open_battery_settings() {
    open_shell_uri(w!("ms-settings:batterysaver"));
}

pub fn open_tray_settings() {
    open_shell_uri(w!("ms-settings:taskbar"));
}

pub fn open_notifications() {
    send_key_combo(&[VK_LWIN, VIRTUAL_KEY(0x4E)]);
}

pub fn open_task_manager() {
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("taskmgr.exe"),
            PCWSTR::null(),
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn open_shell_uri(uri: PCWSTR) {
    unsafe {
        let _ = ShellExecuteW(HWND::default(), w!("open"), uri, PCWSTR::null(), None, SW_SHOWNORMAL);
    }
}

pub fn open_downloads() {
    unsafe {
        if let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_Downloads, KNOWN_FOLDER_FLAG(0), None) {
            let path_str = pwstr_to_string(pwstr);
            CoTaskMemFree(Some(pwstr.0 as *const c_void));
            if !path_str.is_empty() {
                launch_path(Path::new(&path_str));
            }
        }
    }
}

pub fn open_recycle_bin() {
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("explorer.exe"),
            w!("shell:RecycleBinFolder"),
            None,
            SW_SHOWNORMAL,
        );
    }
}

pub fn empty_recycle_bin(hwnd: HWND) {
    unsafe {
        let _ = SHEmptyRecycleBinW(hwnd, PCWSTR::null(), 0);
    }
}

pub fn launch_path(path: &Path) {
    let target = HSTRING::from(path.as_os_str());
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            &target,
            PCWSTR::null(),
            None,
            SW_SHOWNORMAL,
        );
    }
}

fn launch_target(target: &str) {
    if target.starts_with("shell:") {
        let args = HSTRING::from(target);
        unsafe {
            let _ = ShellExecuteW(
                HWND::default(),
                w!("open"),
                w!("explorer.exe"),
                &args,
                None,
                SW_SHOWNORMAL,
            );
        }
    } else {
        launch_path(Path::new(target));
    }
}

fn query_recycle_bin_nonempty() -> bool {
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() {
            info.i64NumItems > 0
        } else {
            false
        }
    }
}

fn query_network_connected() -> bool {
    let mut flags = INTERNET_CONNECTION::default();
    unsafe { InternetGetConnectedState(&mut flags, 0).is_ok() }
}

fn enumerate_live_windows(skip_hwnds: [HWND; 2]) -> Vec<LiveWindow> {
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut collector = EnumCollector {
        skip_hwnds,
        self_pid,
        windows: Vec::new(),
    };
    unsafe {
        let lparam = LPARAM(&mut collector as *mut EnumCollector as isize);
        let _ = EnumWindows(Some(enum_window_cb), lparam);
    }
    collector.windows
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let collector = &mut *(lparam.0 as *mut EnumCollector);
    if collector.skip_hwnds.contains(&hwnd) {
        return true.into();
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return true.into();
    }

    let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
    if !owner.is_invalid() && (ex_style & WS_EX_APPWINDOW.0) == 0 {
        return true.into();
    }

    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return true.into();
    }

    if !IsIconic(hwnd).as_bool() {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok()
            && (rc.right - rc.left <= 0 || rc.bottom - rc.top <= 0)
        {
            return true.into();
        }
    }

    let class_name = read_class_name(hwnd);
    if matches!(
        class_name.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Windows.UI.Core.CoreWindow"
    ) {
        return true.into();
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == collector.self_pid {
        return true.into();
    }

    let title = read_window_title(hwnd);
    if title.is_empty() {
        return true.into();
    }

    let mut resolve_error: Option<String> = None;
    let mut exe_path = match query_pid_exe_path(pid) {
        Ok(p) => Some(p),
        Err(e) => {
            resolve_error = Some(e);
            None
        }
    };

    let mut aumid = query_window_aumid(hwnd);

    if class_name == "ApplicationFrameWindow"
        || exe_path.as_deref().map(is_app_frame_host).unwrap_or(false)
    {
        let (child_exe, child_aumid) = find_uwp_child_info(hwnd);
        if child_exe.is_some() {
            exe_path = child_exe;
            resolve_error = None;
        }
        if aumid.is_none() {
            aumid = child_aumid;
        }
    } else if aumid.is_none()
        && exe_path
            .as_deref()
            .map(is_packaged_windowsapp_path)
            .unwrap_or(false)
    {
        aumid = query_pid_aumid(pid);
    }

    if let Some(ref p) = exe_path {
        if is_ignored_shell_host(p) {
            return true.into();
        }
    }

    let shell_target = match (&aumid, &exe_path) {
        (Some(id), _) => Some(format_apps_folder_target(id)),
        (None, Some(p)) if !is_app_frame_host(p) => Some(p.to_string_lossy().to_string()),
        _ => None,
    };

    let exe_key = match (&aumid, &exe_path) {
        (Some(id), _) => format!("aumid:{}", id.to_ascii_lowercase()),
        (None, Some(p)) if !is_app_frame_host(p) => normalize_key(p),
        _ => {
            if class_name == "ApplicationFrameWindow" {
                format!("uwp:{}", title.to_ascii_lowercase())
            } else {
                format!("hwnd:{pid}")
            }
        }
    };

    collector.windows.push(LiveWindow {
        hwnd,
        pid,
        title,
        exe_path,
        aumid,
        shell_target,
        exe_key,
        resolve_error,
    });

    true.into()
}

pub fn format_apps_folder_target(aumid: &str) -> String {
    format!("shell:AppsFolder\\{aumid}")
}

fn is_app_frame_host(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("applicationframehost.exe"))
        .unwrap_or(false)
}

fn is_packaged_windowsapp_path(path: &Path) -> bool {
    path.to_string_lossy()
        .to_ascii_lowercase()
        .contains(r"\windowsapps\")
}

fn is_ignored_shell_host(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "searchhost.exe"
            | "searchapp.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
    )
}

unsafe fn query_window_aumid(hwnd: HWND) -> Option<String> {
    let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
    let val = store.GetValue(&PKEY_APPUSERMODEL_ID).ok()?;
    let b = BSTR::try_from(&val).ok()?;
    let s = b.to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

unsafe fn query_pid_aumid(pid: u32) -> Option<String> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut len = 0u32;
    let err = GetApplicationUserModelId(handle, &mut len, PWSTR::null());
    if err != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        let _ = CloseHandle(handle);
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let err2 = GetApplicationUserModelId(handle, &mut len, PWSTR(buf.as_mut_ptr()));
    let _ = CloseHandle(handle);
    if err2 != ERROR_SUCCESS || len == 0 {
        return None;
    }
    let trimmed = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..trimmed]);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

unsafe fn find_uwp_child_info(parent: HWND) -> (Option<PathBuf>, Option<String>) {
    struct ChildSearch {
        exe: Option<PathBuf>,
        aumid: Option<String>,
    }
    unsafe extern "system" fn child_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut ChildSearch);
        let mut child_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut child_pid));
        if child_pid != 0 {
            if let Ok(p) = query_pid_exe_path(child_pid) {
                if !is_app_frame_host(&p) {
                    state.exe = Some(p);
                    state.aumid = query_pid_aumid(child_pid).or_else(|| query_window_aumid(hwnd));
                    return false.into();
                }
            }
        }
        true.into()
    }
    let mut search = ChildSearch {
        exe: None,
        aumid: None,
    };
    let _ = EnumChildWindows(
        parent,
        Some(child_cb),
        LPARAM(&mut search as *mut ChildSearch as isize),
    );
    (search.exe, search.aumid)
}

unsafe fn read_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 96];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

unsafe fn read_window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = GetWindowTextW(hwnd, &mut buf);
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

unsafe fn query_pid_exe_path(pid: u32) -> std::result::Result<PathBuf, String> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
        .map_err(|e| format!("OpenProcess: {e}"))?;
    let mut buf = [0u16; 512];
    let mut size = buf.len() as u32;
    let res = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut size,
    );
    let _ = CloseHandle(handle);
    if let Err(e) = res {
        return Err(format!("QueryFullProcessImageNameW: {e}"));
    }
    if size == 0 {
        return Err("QueryFullProcessImageNameW: empty path".into());
    }
    Ok(PathBuf::from(String::from_utf16_lossy(
        &buf[..size as usize],
    )))
}

fn find_override_png(exe_path: Option<&Path>, aumid: Option<&str>) -> Option<PathBuf> {
    let dir = override_icons_dir()?;
    if let Some(p) = exe_path {
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            let candidate = dir.join(format!("{}.png", stem.to_ascii_lowercase()));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(a) = aumid {
        let pkg = a.split('!').next().unwrap_or(a);
        let safe: String = pkg
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let candidate = dir.join(format!("{safe}.png"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn decode_png_override(
    wic: &IWICImagingFactory,
    path: &Path,
) -> std::result::Result<Vec<u8>, String> {
    let wide = HSTRING::from(path.as_os_str());
    unsafe {
        let decoder = wic
            .CreateDecoderFromFilename(
                &wide,
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("CreateDecoderFromFilename: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("GetFrame(0): {e}"))?;
        decode_wic_source_pbgra(wic, &frame.into())
    }
}

fn extract_shell_item_pbgra_128(target: &str) -> std::result::Result<Vec<u8>, String> {
    let wide = HSTRING::from(target);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&wide, None)
            .map_err(|e| format!("SHCreateItemFromParsingName: {e}"))?;

        let mut hbmp: Option<HBITMAP> = None;
        let mut last_err = String::new();
        for flags in [
            SIIGBF_ICONONLY,
            SIIGBF(SIIGBF_ICONONLY.0 | SIIGBF_BIGGERSIZEOK.0),
        ] {
            match factory.GetImage(
                SIZE {
                    cx: ICON_PX as i32,
                    cy: ICON_PX as i32,
                },
                flags,
            ) {
                Ok(b) if !b.is_invalid() => {
                    hbmp = Some(b);
                    break;
                }
                Ok(_) => last_err = "GetImage returned null HBITMAP".into(),
                Err(e) => last_err = format!("GetImage(0x{:x}): {e}", flags.0),
            }
        }

        let Some(hbmp) = hbmp else {
            return Err(last_err);
        };
        let converted = hbitmap_to_pbgra_128(hbmp);
        let _ = DeleteObject(hbmp);
        converted
    }
}

unsafe fn hbitmap_to_pbgra_128(hbmp: HBITMAP) -> std::result::Result<Vec<u8>, String> {
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbmp.0),
        size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut BITMAP as *mut c_void),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return Err("GetObjectW failed on HBITMAP".into());
    }

    let w = bm.bmWidth as u32;
    let h = bm.bmHeight.unsigned_abs();
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down BGRA rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return Err("CreateCompatibleDC failed".into());
    }
    let mut raw = vec![0u8; (w * h * 4) as usize];
    let lines = GetDIBits(
        dc,
        hbmp,
        0,
        h,
        Some(raw.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);

    if lines == 0 {
        return Err("GetDIBits failed".into());
    }

    normalize_bgra_to_premultiplied(&mut raw)?;
    if w == ICON_PX && h == ICON_PX {
        Ok(raw)
    } else {
        Ok(resample_pbgra(&raw, w, h, ICON_PX, ICON_PX))
    }
}

pub(crate) fn normalize_bgra_to_premultiplied(pixels: &mut [u8]) -> std::result::Result<(), String> {
    let mut has_alpha = false;
    let mut is_straight_alpha = false;
    for px in pixels.chunks_exact(4) {
        let a = px[3];
        if a > 0 {
            has_alpha = true;
            if px[0] > a || px[1] > a || px[2] > a {
                is_straight_alpha = true;
                break;
            }
        }
    }
    if !has_alpha {
        return Err("HBITMAP has all-zero alpha channel".into());
    }
    if is_straight_alpha {
        for px in pixels.chunks_exact_mut(4) {
            let a = px[3] as u16;
            px[0] = ((px[0] as u16 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u16 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u16 * a + 127) / 255) as u8;
        }
    }
    Ok(())
}

fn resample_pbgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (dw * dh * 4) as usize];
    for dy in 0..dh {
        let sy_f = (dy as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5;
        let y0 = sy_f.floor().clamp(0.0, (sh - 1) as f32) as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy_f - y0 as f32).clamp(0.0, 1.0);
        for dx in 0..dw {
            let sx_f = (dx as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5;
            let x0 = sx_f.floor().clamp(0.0, (sw - 1) as f32) as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = (sx_f - x0 as f32).clamp(0.0, 1.0);

            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let dst = ((dy * dw + dx) * 4) as usize;

            for c in 0..4 {
                let top = src[i00 + c] as f32 * (1.0 - fx) + src[i10 + c] as f32 * fx;
                let bot = src[i01 + c] as f32 * (1.0 - fx) + src[i11 + c] as f32 * fx;
                out[dst + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn get_window_hicon(hwnd: HWND) -> Option<HICON> {
    unsafe {
        for flag in [ICON_BIG, ICON_SMALL2] {
            let mut result: usize = 0;
            let ok = SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(flag as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                60,
                Some(&mut result),
            );
            if ok.0 != 0 && result != 0 {
                return Some(HICON(result as *mut c_void));
            }
        }

        for idx in [GCLP_HICON, GCLP_HICONSM] {
            let raw = GetClassLongPtrW(hwnd, idx);
            if raw != 0 {
                return Some(HICON(raw as *mut c_void));
            }
        }
        None
    }
}

fn get_extralarge_hicon(path: &Path) -> Option<HICON> {
    let wide = HSTRING::from(path.as_os_str());
    let mut sfi = SHFILEINFOW::default();
    unsafe {
        let res = SHGetFileInfoW(
            &wide,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        );
        if res == 0 {
            return None;
        }
        let list: IImageList = SHGetImageList(SHIL_EXTRALARGE as i32).ok()?;
        list.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0).ok()
    }
}

fn get_file_hicon(path: &Path) -> Option<HICON> {
    let wide = HSTRING::from(path.as_os_str());
    let mut sfi = SHFILEINFOW::default();
    unsafe {
        let res = SHGetFileInfoW(
            &wide,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if res != 0 && !sfi.hIcon.is_invalid() {
            Some(sfi.hIcon)
        } else {
            None
        }
    }
}

fn decode_hicon_pbgra(
    wic: &IWICImagingFactory,
    hicon: HICON,
) -> std::result::Result<Vec<u8>, String> {
    unsafe {
        let bmp = wic
            .CreateBitmapFromHICON(hicon)
            .map_err(|e| format!("CreateBitmapFromHICON: {e}"))?;
        decode_wic_source_pbgra(wic, &bmp.into())
    }
}

unsafe fn decode_wic_source_pbgra(
    wic: &IWICImagingFactory,
    source: &IWICBitmapSource,
) -> std::result::Result<Vec<u8>, String> {
    let converter = wic
        .CreateFormatConverter()
        .map_err(|e| format!("CreateFormatConverter: {e}"))?;
    converter
        .Initialize(
            source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .map_err(|e| format!("FormatConverter::Initialize: {e}"))?;

    let scaler = wic
        .CreateBitmapScaler()
        .map_err(|e| format!("CreateBitmapScaler: {e}"))?;
    scaler
        .Initialize(
            &converter,
            ICON_PX,
            ICON_PX,
            WICBitmapInterpolationModeFant,
        )
        .map_err(|e| format!("BitmapScaler::Initialize: {e}"))?;

    let stride = ICON_PX * 4;
    let mut pixels = vec![0u8; (stride * ICON_PX) as usize];
    scaler
        .CopyPixels(ptr::null(), stride, &mut pixels)
        .map_err(|e| format!("CopyPixels: {e}"))?;
    Ok(pixels)
}

unsafe fn pwstr_to_string(pwstr: PWSTR) -> String {
    if pwstr.0.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *pwstr.0.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, len))
}

fn send_key_combo(keys: &[VIRTUAL_KEY]) {
    let mut inputs = Vec::with_capacity(keys.len() * 2);
    for &vk in keys {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    ..Default::default()
                },
            },
        });
    }
    for &vk in keys.iter().rev() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        });
    }
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn normalize_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

pub fn display_name_for_path(path: &Path) -> String {
    let raw = path
        .file_stem()
        .or_else(|| path.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("App");

    match raw.to_ascii_lowercase().as_str() {
        "explorer" => "File Manager".into(),
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "firefox" => "Firefox".into(),
        "code" => "VS Code".into(),
        "wt" | "windowsterminal" => "Terminal".into(),
        "powershell" | "pwsh" => "PowerShell".into(),
        "notepad" => "Notepad".into(),
        _ => {
            let mut chars = raw.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "App".into(),
            }
        }
    }
}

fn app_data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("MacStyle"))
}

fn override_icons_dir() -> Option<PathBuf> {
    Some(app_data_dir()?.join("icons"))
}

fn log_file_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("dock_icons.log"))
}

fn pins_file_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("dock_pins.txt"))
}

fn load_or_seed_pins() -> Vec<PathBuf> {
    if let Some(path) = pins_file_path() {
        if let Ok(text) = fs::read_to_string(&path) {
            let has_v2 = text
                .lines()
                .next()
                .map(|l| l.trim() == PINS_SCHEMA_HEADER)
                .unwrap_or(false);
            let mut loaded: Vec<PathBuf> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(PathBuf::from)
                .collect();

            if !has_v2 && !loaded.is_empty() {
                loaded.retain(|p| {
                    let name = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    !matches!(
                        name.as_str(),
                        "msedge.exe" | "powershell.exe" | "pwsh.exe" | "notepad.exe" | "wt.exe"
                    )
                });
                save_pins(&loaded);
                return loaded;
            }
            if !loaded.is_empty() {
                return loaded;
            }
        }
    }

    let mut defaults = Vec::new();
    let file_manager = PathBuf::from(r"C:\Windows\explorer.exe");
    if file_manager.exists() {
        defaults.push(file_manager);
    }
    for chrome_candidate in [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ] {
        let p = PathBuf::from(chrome_candidate);
        if p.exists() {
            defaults.push(p);
            break;
        }
    }
    save_pins(&defaults);
    defaults
}

fn save_pins(pins: &[PathBuf]) {
    let Some(path) = pins_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut lines = Vec::with_capacity(pins.len() + 1);
    lines.push(PINS_SCHEMA_HEADER.to_string());
    for p in pins {
        lines.push(p.to_string_lossy().to_string());
    }
    let _ = fs::write(path, lines.join("\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_friendly_display_names() {
        assert_eq!(
            display_name_for_path(Path::new(r"C:\Windows\explorer.exe")),
            "File Manager"
        );
        assert_eq!(
            display_name_for_path(Path::new(r"C:\Tools\myApp.exe")),
            "MyApp"
        );
    }

    #[test]
    fn formats_apps_folder_target_from_aumid() {
        assert_eq!(
            format_apps_folder_target("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
    }

    #[test]
    fn converts_straight_bgra_to_premultiplied() {
        // Straight BGRA: (B=200, G=100, R=50, A=128) -> ~ (100, 50, 25, 128)
        let mut px = vec![200, 100, 50, 128];
        normalize_bgra_to_premultiplied(&mut px).unwrap();
        assert_eq!(px, vec![100, 50, 25, 128]);
    }

    #[test]
    fn extracts_128px_icons_for_explorer_chrome_and_store_aumids() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let expected_len = (ICON_PX * ICON_PX * 4) as usize;
        let targets = [
            r"C:\Windows\explorer.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
            r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        ];
        for target in targets {
            if target.starts_with(r"C:\") && !Path::new(target).exists() {
                continue;
            }
            let px = extract_shell_item_pbgra_128(target)
                .unwrap_or_else(|e| panic!("failed extracting {target}: {e}"));
            assert_eq!(px.len(), expected_len);
            assert!(px.iter().skip(3).step_by(4).any(|&a| a > 0));
        }
    }

    #[test]
    fn evicts_stale_icon_cache_entries() {
        let mut mgr = DockApps::new(HWND::default(), HWND::default(), Instant::now());
        let dummy = Arc::new(vec![0u8; 16]);
        for i in 0..120u64 {
            let key = format!("hwnd:transient:{i}");
            mgr.insert_cached_icon(
                key,
                DockIconPixels {
                    id: 1000 + i,
                    width: 2,
                    height: 2,
                    bgra_premultiplied: Arc::clone(&dummy),
                },
            );
        }
        mgr.prune_icon_cache();
        assert!(mgr.icon_cache.len() <= MAX_CACHE_ENTRIES);
    }
}
