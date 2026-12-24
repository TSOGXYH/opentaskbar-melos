//! Native shared-memory host bridge and lifecycle supervisor for Melos (`AFMediaBar.exe`).
//!
//! OpenTaskbar writes per-monitor slot geometry, DPI, edge, theme, and live auto-hide
//! offsets into `Local\OpenTaskbar.MelosBridge.v1` using a lock-free seqlock header.
//! Melos reads that mapping without cross-process `SetParent` and posts
//! `OpenTaskbar.MelosDesiredExtent` back when its preferred capsule length changes.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use opentaskbar_core::settings::{DockEdge, DockSettings};
use opentaskbar_core::wide;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, PostMessageW, RegisterWindowMessageW,
};

pub(crate) const MAPPING_NAME: &str = "Local\\OpenTaskbar.MelosBridge.v1";
pub(crate) const SLOT_CHANGED_MSG_NAME: &str = "OpenTaskbar.MelosSlotChanged";
pub(crate) const DESIRED_EXTENT_MSG_NAME: &str = "OpenTaskbar.MelosDesiredExtent";

pub(crate) const BRIDGE_MAGIC: u32 = 0x4F54_4D42; // "OTMB"
pub(crate) const BRIDGE_VERSION: u32 = 1;
pub(crate) const MAX_SLOTS: usize = 8;
pub(crate) const HEADER_SIZE: usize = 32;
pub(crate) const SLOT_SIZE: usize = 124;
pub(crate) const MAPPING_SIZE: usize = 1024;

pub(crate) const FLAG_DARK_THEME: u32 = 1 << 0;
pub(crate) const FLAG_ANIMATIONS_ENABLED: u32 = 1 << 1;
pub(crate) const FLAG_HOST_SHUTTING_DOWN: u32 = 1 << 2;

const PAGE_READWRITE: u32 = 0x04;
const FILE_MAP_WRITE: u32 = 0x0002;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ERROR_ALREADY_EXISTS: u32 = 183;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(
        file: HANDLE,
        attributes: *const c_void,
        protect: u32,
        max_size_high: u32,
        max_size_low: u32,
        name: *const u16,
    ) -> HANDLE;
    fn MapViewOfFile(
        mapping: HANDLE,
        access: u32,
        offset_high: u32,
        offset_low: u32,
        bytes_to_map: usize,
    ) -> *mut u8;
    fn UnmapViewOfFile(base: *const c_void) -> i32;
    fn GetLastError() -> u32;
}

/// Per-monitor slot snapshot serialized directly into the shared memory table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MelosSlotEntry {
    pub(crate) dock_hwnd: usize,
    pub(crate) monitor_hmonitor: usize,
    pub(crate) dock_outer: (i32, i32, i32, i32),
    pub(crate) slot_rect: (i32, i32, i32, i32),
    pub(crate) dpi_milli: u32,
    pub(crate) corner_radius_milli_dips: u32,
    pub(crate) edge: DockEdge,
    pub(crate) visible: bool,
    pub(crate) auto_hiding: bool,
    pub(crate) device_name: String,
}

struct BridgeState {
    mapping: usize,
    view: usize,
    generation: u32,
    slots: Vec<MelosSlotEntry>,
    last_flags: u32,
    last_bytes: [u8; MAPPING_SIZE],
    initialized: bool,
    shutting_down: bool,
    child: Option<Child>,
    launch_attempted: bool,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            mapping: 0,
            view: 0,
            generation: 0,
            slots: Vec::new(),
            last_flags: 0,
            last_bytes: [0; MAPPING_SIZE],
            initialized: false,
            shutting_down: false,
            child: None,
            launch_attempted: false,
        }
    }
}

static BRIDGE: OnceLock<Mutex<BridgeState>> = OnceLock::new();
static SLOT_CHANGED_MSG: AtomicU32 = AtomicU32::new(0);
static DESIRED_EXTENT_MSG: AtomicU32 = AtomicU32::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn bridge() -> &'static Mutex<BridgeState> {
    BRIDGE.get_or_init(|| Mutex::new(BridgeState::default()))
}

pub(crate) fn slot_changed_msg() -> u32 {
    let cached = SLOT_CHANGED_MSG.load(Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let name = wide(SLOT_CHANGED_MSG_NAME);
    // SAFETY: NUL-terminated static message identifier.
    let id = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    SLOT_CHANGED_MSG.store(id, Ordering::Release);
    id
}

pub(crate) fn desired_extent_msg() -> u32 {
    let cached = DESIRED_EXTENT_MSG.load(Ordering::Acquire);
    if cached != 0 {
        return cached;
    }
    let name = wide(DESIRED_EXTENT_MSG_NAME);
    // SAFETY: NUL-terminated static message identifier.
    let id = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    DESIRED_EXTENT_MSG.store(id, Ordering::Release);
    id
}

fn edge_code(edge: DockEdge) -> u8 {
    match edge {
        DockEdge::Left => 1,
        DockEdge::Right => 2,
        DockEdge::Bottom | DockEdge::Unknown => 0,
    }
}

/// Serializes header + slots into a fixed 1024-byte little-endian frame matching
/// `OpenTaskbarHostBridge.TryParseSnapshot` in Melos byte for byte.
pub(crate) fn encode_snapshot(
    generation: u32,
    host_pid: u32,
    flags: u32,
    slots: &[MelosSlotEntry],
    out: &mut [u8; MAPPING_SIZE],
) {
    out.fill(0);
    let count = slots.len().min(MAX_SLOTS);
    out[0..4].copy_from_slice(&BRIDGE_MAGIC.to_le_bytes());
    out[4..8].copy_from_slice(&BRIDGE_VERSION.to_le_bytes());
    out[8..12].copy_from_slice(&generation.to_le_bytes());
    out[12..16].copy_from_slice(&host_pid.to_le_bytes());
    out[16..20].copy_from_slice(&flags.to_le_bytes());
    out[20..24].copy_from_slice(&(count as u32).to_le_bytes());

    for (i, slot) in slots.iter().take(count).enumerate() {
        let base = HEADER_SIZE + i * SLOT_SIZE;
        let entry = &mut out[base..base + SLOT_SIZE];
        entry[0..8].copy_from_slice(&(slot.dock_hwnd as u64).to_le_bytes());
        entry[8..16].copy_from_slice(&(slot.monitor_hmonitor as u64).to_le_bytes());
        entry[16..20].copy_from_slice(&slot.dock_outer.0.to_le_bytes());
        entry[20..24].copy_from_slice(&slot.dock_outer.1.to_le_bytes());
        entry[24..28].copy_from_slice(&slot.dock_outer.2.to_le_bytes());
        entry[28..32].copy_from_slice(&slot.dock_outer.3.to_le_bytes());
        entry[32..36].copy_from_slice(&slot.slot_rect.0.to_le_bytes());
        entry[36..40].copy_from_slice(&slot.slot_rect.1.to_le_bytes());
        entry[40..44].copy_from_slice(&slot.slot_rect.2.to_le_bytes());
        entry[44..48].copy_from_slice(&slot.slot_rect.3.to_le_bytes());
        entry[48..52].copy_from_slice(&slot.dpi_milli.to_le_bytes());
        entry[52..56].copy_from_slice(&slot.corner_radius_milli_dips.to_le_bytes());
        entry[56] = edge_code(slot.edge);
        entry[57] = u8::from(slot.visible);
        entry[58] = u8::from(slot.auto_hiding);
        entry[59] = 0;

        let utf16: Vec<u16> = slot.device_name.encode_utf16().take(31).collect();
        for (idx, unit) in utf16.iter().enumerate() {
            let off = 60 + idx * 2;
            entry[off..off + 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
}

fn ensure_mapped(state: &mut BridgeState) -> bool {
    if state.view != 0 {
        return true;
    }
    let name = wide(MAPPING_NAME);
    // SAFETY: Creates or re-opens a 1024-byte pagefile-backed named mapping scoped to the session.
    let mapping = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            MAPPING_SIZE as u32,
            name.as_ptr(),
        )
    };
    if mapping.is_null() {
        return false;
    }
    // SAFETY: `GetLastError` reads thread-local error state set by `CreateFileMappingW`.
    let _already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // SAFETY: `mapping` is a valid session mapping handle of at least `MAPPING_SIZE` bytes.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, MAPPING_SIZE) };
    if view.is_null() {
        // SAFETY: `mapping` is non-null and not yet stored in `state`.
        unsafe {
            CloseHandle(mapping);
        }
        return false;
    }
    state.mapping = mapping as usize;
    state.view = view as usize;
    state.initialized = true;
    true
}

fn commit_locked(state: &mut BridgeState, flags: u32, notify: bool) {
    if !ensure_mapped(state) {
        return;
    }
    let odd_gen = state.generation.wrapping_add(1) | 1;
    let even_gen = odd_gen.wrapping_add(1);
    let mut frame = [0u8; MAPPING_SIZE];
    encode_snapshot(
        even_gen,
        std::process::id(),
        flags,
        &state.slots,
        &mut frame,
    );

    // Skip identical writes (ignoring generation bytes 8..12) so idle ticks send 0 broadcasts.
    let unchanged = state.generation != 0
        && state.last_flags == flags
        && state.last_bytes[0..8] == frame[0..8]
        && state.last_bytes[12..] == frame[12..];
    if unchanged {
        return;
    }

    let ptr = state.view as *mut u8;
    // SAFETY: `view` points to a mapped 1024-byte read/write region owned by `state`.
    unsafe {
        std::ptr::write_volatile(ptr.add(8).cast::<u32>(), odd_gen);
        std::sync::atomic::fence(Ordering::SeqCst);
        std::ptr::copy_nonoverlapping(frame.as_ptr(), ptr, MAPPING_SIZE);
        std::ptr::write_volatile(ptr.add(8).cast::<u32>(), odd_gen);
        std::sync::atomic::fence(Ordering::SeqCst);
        std::ptr::write_volatile(ptr.add(8).cast::<u32>(), even_gen);
    }
    state.generation = even_gen;
    state.last_flags = flags;
    state.last_bytes = frame;

    if notify {
        let msg = slot_changed_msg();
        if msg != 0 {
            // SAFETY: asynchronous broadcast wakes Melos immediately without blocking Explorer.
            unsafe {
                let _ = PostMessageW(HWND_BROADCAST as HWND, msg, even_gen as usize, 0);
            }
        }
    }
}

/// Publishes or updates one monitor's Melos slot rect and flags.
pub(crate) fn publish_slot(entry: MelosSlotEntry, is_dark: bool, animations_enabled: bool) {
    if SHUTTING_DOWN.load(Ordering::Acquire) {
        return;
    }
    let Ok(mut state) = bridge().lock() else {
        return;
    };
    if state.shutting_down {
        return;
    }
    if let Some(existing) = state
        .slots
        .iter_mut()
        .find(|slot| slot.dock_hwnd == entry.dock_hwnd)
    {
        *existing = entry;
    } else if state.slots.len() < MAX_SLOTS {
        state.slots.push(entry);
    } else if let Some(first) = state.slots.first_mut() {
        *first = entry;
    }
    let mut flags = 0u32;
    if is_dark {
        flags |= FLAG_DARK_THEME;
    }
    if animations_enabled {
        flags |= FLAG_ANIMATIONS_ENABLED;
    }
    commit_locked(&mut state, flags, true);
}

/// Removes a dock monitor's slot (e.g., when disabled or its window is destroyed).
pub(crate) fn remove_slot(dock_hwnd: usize) {
    let Ok(mut state) = bridge().lock() else {
        return;
    };
    let prev = state.slots.len();
    state.slots.retain(|slot| slot.dock_hwnd != dock_hwnd);
    if state.slots.len() != prev && state.view != 0 {
        let flags = state.last_flags;
        commit_locked(&mut state, flags, true);
    }
}

/// Marks the host as shutting down so Melos cleanly detaches back or exits.
pub(crate) fn begin_shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    let Ok(mut state) = bridge().lock() else {
        return;
    };
    state.shutting_down = true;
    state.slots.clear();
    if state.view != 0 {
        commit_locked(&mut state, FLAG_HOST_SHUTTING_DOWN, true);
    }
    if let Some(mut child) = state.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if state.view != 0 {
        // SAFETY: `state.view` was returned by `MapViewOfFile` and is cleared immediately.
        unsafe {
            let _ = UnmapViewOfFile(state.view as *const c_void);
        }
        state.view = 0;
    }
    if state.mapping != 0 {
        // SAFETY: `state.mapping` was returned by `CreateFileMappingW` and is cleared immediately.
        unsafe {
            let _ = CloseHandle(state.mapping as HANDLE);
        }
        state.mapping = 0;
    }
}

fn discover_melos_executable(explicit: &str, current_exe: Option<&Path>) -> Option<PathBuf> {
    if !explicit.is_empty() {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            for rel in [
                Path::new("Melos").join("AFMediaBar.exe"),
                Path::new("melos").join("AFMediaBar.exe"),
                PathBuf::from("AFMediaBar.exe"),
            ] {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        match opentaskbar_core::melos_bundle::ensure_extracted_from_exe(
            exe,
            &opentaskbar_core::paths::melos_runtime_root(),
        ) {
            Ok(Some(path)) => {
                opentaskbar_core::log::info(format!("Melos runtime ready at {}", path.display()));
                return Some(path);
            }
            Ok(None) => {}
            Err(err) => {
                opentaskbar_core::log::warn(format!(
                    "Could not extract bundled Melos runtime: {err}"
                ));
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        for rel in [
            Path::new("Programs").join("Melos").join("AFMediaBar.exe"),
            Path::new("AFMediaBar").join("AFMediaBar.exe"),
        ] {
            let candidate = base.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Ensures bundled Melos (`AFMediaBar.exe`) is running once per session when enabled.
/// Runs discovery and first-run overlay extraction on a background thread so the dock
/// renders its first frame immediately.
pub(crate) fn ensure_melos_running(settings: &DockSettings) {
    if SHUTTING_DOWN.load(Ordering::Acquire)
        || !settings.melos_host_enabled()
        || !settings.melos_auto_launch()
    {
        return;
    }
    {
        let Ok(mut state) = bridge().lock() else {
            return;
        };
        if state.shutting_down {
            return;
        }
        if let Some(child) = state.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return,
                _ => state.child = None,
            }
        }
        if state.launch_attempted {
            return;
        }
        state.launch_attempted = true;
    }

    let explicit = settings.melos_executable_path();
    let current_exe = std::env::current_exe().ok();
    let spawned = std::thread::Builder::new()
        .name("opentaskbar-melos-launch".into())
        .spawn(move || {
            let Some(path) = discover_melos_executable(&explicit, current_exe.as_deref()) else {
                return;
            };
            if SHUTTING_DOWN.load(Ordering::Acquire) {
                return;
            }
            let mut cmd = Command::new(&path);
            cmd.arg("--startup");
            if let Some(parent) = path.parent() {
                cmd.current_dir(parent);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            {
                use std::os::windows::process::CommandExt as _;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            match cmd.spawn() {
                Ok(child) => {
                    let deferred_kill = if let Ok(mut state) = bridge().lock() {
                        if SHUTTING_DOWN.load(Ordering::Acquire) || state.shutting_down {
                            Some(child)
                        } else {
                            state.child = Some(child);
                            None
                        }
                    } else {
                        Some(child)
                    };
                    if let Some(mut unwanted) = deferred_kill {
                        let _ = unwanted.kill();
                        let _ = unwanted.wait();
                    }
                }
                Err(err) => {
                    opentaskbar_core::log::warn(format!(
                        "Could not launch Melos from {}: {err}",
                        path.display()
                    ));
                }
            }
        });
    if let Err(err) = spawned {
        if let Ok(mut state) = bridge().lock() {
            state.launch_attempted = false;
        }
        opentaskbar_core::log::warn(format!("Could not start Melos launcher thread: {err}"));
    }
}

/// Resets launch gating after the user toggles Melos off and back on in Settings.
pub(crate) fn reset_launch_attempt() {
    if let Ok(mut state) = bridge().lock() {
        state.launch_attempted = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_snapshot_matches_melos_binary_layout() {
        let mut buf = [0u8; MAPPING_SIZE];
        let entry = MelosSlotEntry {
            dock_hwnd: 0x0010_2030,
            monitor_hmonitor: 0x44,
            dock_outer: (0, 1020, 1920, 1080),
            slot_rect: (120, 1024, 380, 1076),
            dpi_milli: 1250,
            corner_radius_milli_dips: 14000,
            edge: DockEdge::Right,
            visible: true,
            auto_hiding: false,
            device_name: r"\\.\DISPLAY2".to_owned(),
        };
        encode_snapshot(
            4,
            1234,
            FLAG_DARK_THEME | FLAG_ANIMATIONS_ENABLED,
            &[entry],
            &mut buf,
        );

        assert_eq!(
            u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            BRIDGE_MAGIC
        );
        assert_eq!(
            u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            BRIDGE_VERSION
        );
        assert_eq!(u32::from_le_bytes(buf[8..12].try_into().unwrap()), 4);
        assert_eq!(u32::from_le_bytes(buf[12..16].try_into().unwrap()), 1234);
        assert_eq!(u32::from_le_bytes(buf[20..24].try_into().unwrap()), 1);

        let slot = &buf[HEADER_SIZE..HEADER_SIZE + SLOT_SIZE];
        assert_eq!(
            u64::from_le_bytes(slot[0..8].try_into().unwrap()),
            0x0010_2030
        );
        assert_eq!(i32::from_le_bytes(slot[32..36].try_into().unwrap()), 120);
        assert_eq!(i32::from_le_bytes(slot[40..44].try_into().unwrap()), 380);
        assert_eq!(u32::from_le_bytes(slot[48..52].try_into().unwrap()), 1250);
        assert_eq!(slot[56], 2);
        assert_eq!(slot[57], 1);
        assert_eq!(slot[58], 0);
        let decoded: Vec<u16> = slot[60..124]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        assert_eq!(String::from_utf16(&decoded).unwrap(), r"\\.\DISPLAY2");
    }
}
