//! Influences that leave no entry in the module list: handles held by other
//! processes, patched system code, loader environment variables and Vulkan
//! implicit layers. Used by Process Properties -> Influences.
//!
//! Every probe answers with an error, or says what it had to leave out, when
//! Windows refuses it. "Nothing found" is only ever the result of looking.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use tm_core::TmError;
use tm_core::model::{
    CodePatchInfo, CodePatchScan, DebuggerInfo, HandleAudit, HandleHolderInfo, HardwareBreakpoints,
    MemoryScan, PatchTarget, VulkanLayerInfo,
};
use windows::Wdk::System::Threading::{ProcessBasicInformation, ProcessWow64Information};
use windows::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, HANDLE};
use windows::Win32::System::Threading as th;
use windows::Win32::System::Threading::PROCESS_BASIC_INFORMATION;

use super::authenticode::{SignatureStatus, is_local_path, verify_file_signature};
use super::process_influences::{
    self as checks, is_under_system_root, registry_error, registry_missing,
};
use super::process_ops::{
    acquire_debug_privilege, open_process_verified, refuse_protected_process_for_invasive_op,
};
use super::win32::memory::{self, ImageView, PAGE_SIZE};
use super::win32::registry::{self, CURRENT_USER, LOCAL_MACHINE};
use super::win32::{RawWin32, api, handle, info};
use crate::actions::ProcessModule;

// --------------------------------------------------- checks the service can run

/// The checks that need more rights than an ordinary GUI token may have. They
/// take nothing but the process, so the core service can run them as they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfluenceProbe {
    Handles,
    Memory,
    Debugger,
    Breakpoints,
    CodePatches,
    Environment,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfluenceAnswer {
    Handles(HandleAudit),
    Memory(MemoryScan),
    Debugger(DebuggerInfo),
    Breakpoints(HardwareBreakpoints),
    CodePatches(CodePatchScan),
    Environment(Vec<(String, String)>),
}

impl InfluenceAnswer {
    pub fn probe(&self) -> InfluenceProbe {
        match self {
            Self::Handles(_) => InfluenceProbe::Handles,
            Self::Memory(_) => InfluenceProbe::Memory,
            Self::Debugger(_) => InfluenceProbe::Debugger,
            Self::Breakpoints(_) => InfluenceProbe::Breakpoints,
            Self::CodePatches(_) => InfluenceProbe::CodePatches,
            Self::Environment(_) => InfluenceProbe::Environment,
        }
    }

    /// No part of the answer is missing for want of rights.
    pub fn complete(&self) -> bool {
        match self {
            Self::Handles(audit) => audit.unchecked == 0,
            Self::Debugger(info) => info.peb_being_debugged.is_some(),
            Self::Breakpoints(info) => info.unreadable == 0,
            Self::Memory(_) | Self::CodePatches(_) | Self::Environment(_) => true,
        }
    }
}

/// Run one check with the rights of this process.
pub(super) fn run_probe(
    role: super::etw::TraceRole,
    pid: u32,
    start: Option<i64>,
    probe: InfluenceProbe,
) -> Result<InfluenceAnswer, TmError> {
    // The audit looks at the handle table and never into the target.
    if probe != InfluenceProbe::Handles {
        refuse_protected_process_for_invasive_op(pid, start, "influence check")?;
    }
    let modules = || super::list_process_modules_with_fallback(role, pid, start);
    Ok(match probe {
        InfluenceProbe::Handles => InfluenceAnswer::Handles(audit_process_handles(pid, start)?),
        InfluenceProbe::Memory => {
            InfluenceAnswer::Memory(checks::scan_unbacked_memory(pid, start, &modules()?)?)
        }
        InfluenceProbe::Debugger => InfluenceAnswer::Debugger(checks::detect_debugger(pid, start)?),
        InfluenceProbe::Breakpoints => {
            let list = super::process_threads::list_process_threads(pid, start)?;
            InfluenceAnswer::Breakpoints(checks::hardware_breakpoints(&list.threads))
        }
        InfluenceProbe::CodePatches => {
            InfluenceAnswer::CodePatches(scan_code_patches(pid, start, &modules()?)?)
        }
        InfluenceProbe::Environment => {
            InfluenceAnswer::Environment(loader_environment(pid, start)?)
        }
    })
}

// ------------------------------------------------------------------ runtimes

/// Modules of runtimes that generate machine code while they run. Executable
/// memory outside of modules is their normal way of working.
const JIT_MODULES: &[(&str, &str)] = &[
    ("clrjit.dll", ".NET"),
    ("coreclr.dll", ".NET"),
    ("clr.dll", ".NET"),
    ("mscorwks.dll", ".NET"),
    ("jvm.dll", "Java"),
    ("chrome.dll", "V8 (Chromium)"),
    ("chrome_child.dll", "V8 (Chromium)"),
    ("msedge.dll", "V8 (Chromium)"),
    ("msedgewebview2.dll", "V8 (Chromium)"),
    ("libcef.dll", "V8 (Chromium)"),
    ("v8.dll", "V8"),
    ("libnode.dll", "V8 (Node.js)"),
    ("qt5webenginecore.dll", "V8 (Chromium)"),
    ("qt6webenginecore.dll", "V8 (Chromium)"),
    ("qt6qml.dll", "Qt QML"),
    ("qt5qml.dll", "Qt QML"),
    ("xul.dll", "SpiderMonkey (Firefox)"),
    ("mozjs.dll", "SpiderMonkey"),
    ("javascriptcore.dll", "JavaScriptCore"),
    ("chakra.dll", "Chakra"),
    ("chakracore.dll", "Chakra"),
    ("jscript9.dll", "Chakra"),
    ("mono-2.0-bdwgc.dll", "Mono"),
    ("mono-2.0-sgen.dll", "Mono"),
    ("mono.dll", "Mono"),
    ("lua51.dll", "LuaJIT"),
    ("luajit.dll", "LuaJIT"),
    ("d3d10warp.dll", "Direct3D WARP"),
];

/// Files Chromium-based programs (Electron) ship next to an executable that has
/// V8 linked in and therefore no module to recognise it by.
const V8_SNAPSHOTS: &[&str] = &["v8_context_snapshot.bin", "snapshot_blob.bin"];

/// The runtime in the process that generates code, if there is a known one.
pub fn jit_runtime(modules: &[ProcessModule], exe_path: &Path) -> Option<&'static str> {
    if let Some((_, runtime)) = JIT_MODULES.iter().find(|(file, _)| {
        modules
            .iter()
            .any(|module| module.name.eq_ignore_ascii_case(file))
    }) {
        return Some(runtime);
    }
    if exe_path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("node.exe"))
    {
        return Some("V8 (Node.js)");
    }
    let dir = exe_path
        .parent()
        .filter(|dir| is_local_path(&dir.to_string_lossy()))?;
    V8_SNAPSHOTS
        .iter()
        .any(|file| dir.join(file).is_file())
        .then_some("V8 (Chromium)")
}

/// Overlay, capture and tuning programs by the DLL or program they are known
/// for. A name proves nothing, so callers say "looks like".
const KNOWN_PRODUCTS: &[(&str, &str)] = &[
    ("rtsshooks.dll", "RivaTuner Statistics Server"),
    ("rtsshooks64.dll", "RivaTuner Statistics Server"),
    ("rtss.exe", "RivaTuner Statistics Server"),
    ("rtssvklayer64.dll", "RivaTuner Statistics Server"),
    ("rtssvklayer32.dll", "RivaTuner Statistics Server"),
    ("msiafterburner.exe", "MSI Afterburner"),
    ("gameoverlayrenderer.dll", "Steam"),
    ("gameoverlayrenderer64.dll", "Steam"),
    ("steamoverlayvulkanlayer.dll", "Steam"),
    ("steamoverlayvulkanlayer64.dll", "Steam"),
    ("steam.exe", "Steam"),
    ("gameoverlayui.exe", "Steam"),
    ("gameoverlayui64.exe", "Steam"),
    ("discordhook.dll", "Discord"),
    ("discordhook64.dll", "Discord"),
    ("discord.exe", "Discord"),
    ("graphics-hook32.dll", "OBS Studio"),
    ("graphics-hook64.dll", "OBS Studio"),
    ("obs64.exe", "OBS Studio"),
    ("nvspcap.dll", "NVIDIA overlay"),
    ("nvspcap64.dll", "NVIDIA overlay"),
    ("nvidia overlay.exe", "NVIDIA overlay"),
    ("nvidia share.exe", "NVIDIA overlay"),
    ("amdihk32.dll", "AMD Software"),
    ("amdihk64.dll", "AMD Software"),
    ("radeonsoftware.exe", "AMD Software"),
    ("eosovh-win32-shipping.dll", "Epic Games"),
    ("eosovh-win64-shipping.dll", "Epic Games"),
    ("igo32.dll", "EA app"),
    ("igo64.dll", "EA app"),
    ("overlay.dll", "Ubisoft Connect"),
    ("overlay64.dll", "Ubisoft Connect"),
    ("owclient.dll", "Overwolf"),
    ("overwolf.exe", "Overwolf"),
    ("reshade32.dll", "ReShade"),
    ("reshade64.dll", "ReShade"),
    ("specialk32.dll", "Special K"),
    ("specialk64.dll", "Special K"),
];

/// The product a file name is known for.
pub fn known_product(file_name: &str) -> Option<&'static str> {
    KNOWN_PRODUCTS
        .iter()
        .find(|(file, _)| file_name.eq_ignore_ascii_case(file))
        .map(|(_, product)| *product)
}

// ------------------------------------------------------------------- handles

/// Rights that let the holder read or change the target: create thread, VM
/// operation, VM read, VM write.
const MEMORY_RIGHTS: u32 = 0x0002 | 0x0008 | 0x0010 | 0x0020;

/// Which processes hold a handle to `pid` that reads or changes its memory.
/// This is how memory editors, external cheats and injectors reach a process
/// without putting a DLL into it.
///
/// An elevated caller gets kernel object addresses and compares them. Without
/// them every candidate handle is duplicated and asked which process it means;
/// that works for the user's own processes, and the others are counted in
/// `unchecked`.
pub fn audit_process_handles(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<HandleAudit, TmError> {
    let (access_by_pid, unchecked) = handles_to(pid, expected_start_epoch_s)?;
    // TaskMan and its service look into processes for this very page.
    let own_images: Vec<PathBuf> = [
        std::env::current_exe().ok(),
        super::core_service::expected_installed_gui_path().ok(),
        super::core_service::expected_installed_service_path().ok(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let names: HashMap<u32, String> = handle::processes()
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            (
                entry.th32ProcessID,
                super::win32::from_wide(&entry.szExeFile),
            )
        })
        .collect();
    let holders = access_by_pid
        .into_iter()
        .filter_map(|(holder, access)| {
            let path = process_path(holder);
            if let Some(path) = path.as_deref() {
                let ours = own_images
                    .iter()
                    .any(|own| own.as_os_str().eq_ignore_ascii_case(path));
                if ours || is_windows_program(path) {
                    return None;
                }
            }
            Some(HandleHolderInfo {
                pid: holder,
                name: names.get(&holder).cloned().unwrap_or_default(),
                path,
                access,
            })
        })
        .collect();
    Ok(HandleAudit { holders, unchecked })
}

/// The memory rights every other process has to `pid`, and how many processes
/// could not be checked.
fn handles_to(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<(BTreeMap<u32, u32>, usize), TmError> {
    let _debug_priv = acquire_debug_privilege();
    // Held until the end, so the PID cannot be reused underneath the audit.
    let own_handle = open_process_verified(
        pid,
        th::PROCESS_QUERY_LIMITED_INFORMATION,
        expected_start_epoch_s,
    )?;
    let table = super::process_file_io::system_handle_objects()
        .ok_or_else(|| TmError::platform("system handle table", "the query was refused"))?;
    let self_pid = std::process::id() as usize;
    let own_value = own_handle.raw().0 as usize;
    let own = table
        .iter()
        .find(|entry| entry.pid == self_pid && entry.handle_value == own_value)
        .copied()
        .ok_or_else(|| TmError::platform("system handle table", "own handle is missing"))?;

    let mut access_by_pid: BTreeMap<u32, u32> = BTreeMap::new();
    let mut unchecked: HashSet<u32> = HashSet::new();
    let mut sources: HashMap<u32, Option<handle::OwnedHandle>> = HashMap::new();
    for entry in table {
        let holder = entry.pid as u32;
        if entry.object_type_index != own.object_type_index
            || entry.granted_access & MEMORY_RIGHTS == 0
            || holder as usize == self_pid
            || holder == pid
            || holder <= 4
        {
            continue;
        }
        let refers_to_target = if own.object != 0 {
            Some(entry.object == own.object)
        } else {
            sources
                .entry(holder)
                .or_insert_with(|| handle::open_process(th::PROCESS_DUP_HANDLE, holder).ok())
                .as_ref()
                .and_then(|source| {
                    handle::duplicate_here(
                        source.raw(),
                        HANDLE(entry.handle_value as *mut _),
                        th::PROCESS_QUERY_LIMITED_INFORMATION.0,
                        DUPLICATE_HANDLE_OPTIONS(0),
                    )
                    .ok()
                })
                .map(|copy| api::GetProcessId(copy.raw()) == pid)
        };
        match refers_to_target {
            Some(true) => *access_by_pid.entry(holder).or_default() |= entry.granted_access,
            Some(false) => {}
            None => {
                unchecked.insert(holder);
            }
        }
    }
    Ok((access_by_pid, unchecked.len()))
}

/// The Win32 image path of a running process.
pub(super) fn process_path(pid: u32) -> Option<String> {
    let process = handle::open_process(th::PROCESS_QUERY_LIMITED_INFORMATION, pid).ok()?;
    handle::process_image_path(process.raw(), th::PROCESS_NAME_WIN32).ok()
}

/// A program in the Windows directory with Microsoft's signature.
pub(super) fn is_windows_program(path: &str) -> bool {
    is_under_system_root(Path::new(path))
        && verify_file_signature(path) == SignatureStatus::Microsoft
}

// --------------------------------------------------------------- environment

/// Variables that make a runtime or loader bring foreign code into the process.
const LOADER_VARIABLES: &[&str] = &[
    "__COMPAT_LAYER",
    "COR_ENABLE_PROFILING",
    "COR_PROFILER",
    "COR_PROFILER_PATH",
    "COR_PROFILER_PATH_32",
    "COR_PROFILER_PATH_64",
    "CORECLR_ENABLE_PROFILING",
    "CORECLR_PROFILER",
    "CORECLR_PROFILER_PATH",
    "CORECLR_PROFILER_PATH_32",
    "CORECLR_PROFILER_PATH_64",
    "DOTNET_STARTUP_HOOKS",
    "DOTNET_ADDITIONAL_DEPS",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "NODE_OPTIONS",
    "VK_INSTANCE_LAYERS",
    "VK_LAYER_PATH",
    "VK_ADD_LAYER_PATH",
    "VK_IMPLICIT_LAYER_PATH",
    "VK_ADD_IMPLICIT_LAYER_PATH",
    "VK_LOADER_LAYERS_ENABLE",
];

/// The loader variables in the environment of `pid`. Only these leave the
/// function: an environment can hold secrets.
pub fn loader_environment(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
) -> Result<Vec<(String, String)>, TmError> {
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ,
        expected_start_epoch_s,
    )?;
    let block = environment_block(process.raw())
        .ok_or_else(|| TmError::platform("environment", "the block could not be read"))?;
    Ok(loader_variables(&block))
}

/// The raw UTF-16 environment block of a process.
fn environment_block(process: HANDLE) -> Option<Vec<u8>> {
    /// More than Windows allows for a block by a wide margin.
    const MAX_BLOCK: usize = 4 << 20;
    // A 32-bit process on 64-bit Windows has two PEBs and uses the 32-bit one.
    let peb32: usize = info::nt_process(process, ProcessWow64Information)?;
    let (address, size) = if peb32 != 0 {
        let read = |address: u64| memory::read_process_value::<u32>(process, address);
        let parameters = u64::from(read(peb32 as u64 + 0x10)?);
        (
            u64::from(read(parameters + 0x48)?),
            read(parameters + 0x290)? as usize,
        )
    } else {
        let basic: PROCESS_BASIC_INFORMATION = info::nt_process(process, ProcessBasicInformation)?;
        let read = |address: u64| memory::read_process_value::<u64>(process, address);
        let parameters = read(basic.PebBaseAddress as usize as u64 + 0x20)?;
        (read(parameters + 0x80)?, read(parameters + 0x3F0)? as usize)
    };
    if address == 0 || size == 0 || size > MAX_BLOCK {
        return None;
    }
    let mut block = vec![0u8; size];
    (memory::read_process(process, address, &mut block) == size).then_some(block)
}

/// Pick the loader variables out of a `NAME=value\0...\0\0` block.
fn loader_variables(block: &[u8]) -> Vec<(String, String)> {
    let units: Vec<u16> = block
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    units
        .split(|unit| *unit == 0)
        .take_while(|entry| !entry.is_empty())
        .filter_map(|entry| {
            let entry = String::from_utf16_lossy(entry);
            let (name, value) = entry.split_once('=')?;
            let known = LOADER_VARIABLES
                .iter()
                .any(|variable| name.eq_ignore_ascii_case(variable));
            // `COR_ENABLE_PROFILING=0` switches profiling off.
            let off = name.to_ascii_uppercase().ends_with("_ENABLE_PROFILING") && value != "1";
            (known && !off && !value.is_empty()).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

// ------------------------------------------------------------- Vulkan layers

const VULKAN_LAYERS: &str = r"SOFTWARE\Khronos\Vulkan\ImplicitLayers";
const VULKAN_LAYERS_WOW64: &str = r"SOFTWARE\WOW6432Node\Khronos\Vulkan\ImplicitLayers";

/// The implicit layers the Vulkan loader adds to programs of this bitness, and
/// the manifests that could not be read.
pub fn vulkan_implicit_layers(wow64: bool) -> Result<(Vec<VulkanLayerInfo>, Vec<String>), TmError> {
    let machine = if wow64 {
        VULKAN_LAYERS_WOW64
    } else {
        VULKAN_LAYERS
    };
    let mut layers = Vec::new();
    let mut unreadable = Vec::new();
    for (root, path) in [(LOCAL_MACHINE, machine), (CURRENT_USER, VULKAN_LAYERS)] {
        let key = match root.open(path) {
            Ok(key) => key,
            Err(error) if registry_missing(&error) => continue,
            Err(error) => return Err(registry_error(&error)),
        };
        for (manifest, value) in key.values().map_err(|error| registry_error(&error))? {
            // The value name is the manifest, and 0 means enabled.
            let enabled = value.ty() == registry::Type::U32 && value.iter().all(|byte| *byte == 0);
            if !enabled {
                continue;
            }
            // The loader skips what an uninstalled program left behind.
            if is_local_path(&manifest) && !Path::new(&manifest).exists() {
                continue;
            }
            match read_manifest(&manifest) {
                Some(found) => layers.extend(found),
                None => unreadable.push(manifest),
            }
        }
    }
    Ok((layers, unreadable))
}

fn read_manifest(manifest: &str) -> Option<Vec<VulkanLayerInfo>> {
    use std::io::Read;
    const MAX_MANIFEST: u64 = 1 << 20;
    if !is_local_path(manifest) {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(manifest)
        .ok()?
        .take(MAX_MANIFEST)
        .read_to_string(&mut text)
        .ok()?;
    parse_manifest(manifest, &text)
}

/// The layers a manifest declares: one in `layer`, or several in `layers`.
fn parse_manifest(manifest: &str, text: &str) -> Option<Vec<VulkanLayerInfo>> {
    let json: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let declared: Vec<&serde_json::Value> = match (json.get("layer"), json.get("layers")) {
        (Some(layer), _) => vec![layer],
        (None, Some(layers)) => layers.as_array()?.iter().collect(),
        (None, None) => return None,
    };
    let text_of = |layer: &serde_json::Value, key: &str| {
        layer
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Some(
        declared
            .into_iter()
            .map(|layer| VulkanLayerInfo {
                name: text_of(layer, "name"),
                description: text_of(layer, "description"),
                manifest: manifest.to_string(),
                library: layer_library(manifest, &text_of(layer, "library_path")),
            })
            .collect(),
    )
}

/// `library_path` as the Vulkan loader reads it: a bare name is searched for,
/// anything else is relative to the manifest.
fn layer_library(manifest: &str, library: &str) -> String {
    let library = library.replace('/', r"\");
    if !library.contains('\\') || Path::new(&library).is_absolute() {
        return library;
    }
    let mut path = PathBuf::from(manifest);
    path.pop();
    for part in library.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path.to_string_lossy().into_owned()
}

// -------------------------------------------------------------- code patches

/// System DLLs that hooks patch: the system call and loader layer, input, and
/// everything a frame passes through.
const WATCHED_MODULES: &[&str] = &[
    "ntdll.dll",
    "kernel32.dll",
    "kernelbase.dll",
    "user32.dll",
    "win32u.dll",
    "gdi32.dll",
    "ws2_32.dll",
    "dxgi.dll",
    "d3d9.dll",
    "d3d11.dll",
    "d3d12.dll",
    "opengl32.dll",
    "vulkan-1.dll",
    "dinput8.dll",
    "xinput1_4.dll",
];

const MAX_PATCHES: usize = 64;
/// Changed bytes this close together are one patch.
const PATCH_GAP: usize = 16;

/// Compare the code of the watched system DLLs in `pid` with their files.
///
/// Only pages the process has its own copy of are read: an untouched page is
/// shared with every other process, which the working set tells without reading
/// it. Such a page is then compared byte by byte, because Windows also makes
/// private copies for other reasons.
pub fn scan_code_patches(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    modules: &[ProcessModule],
) -> Result<CodePatchScan, TmError> {
    let watched: Vec<&ProcessModule> = modules
        .iter()
        .filter(|module| {
            WATCHED_MODULES
                .iter()
                .any(|name| module.name.eq_ignore_ascii_case(name))
                && in_system_directory(Path::new(&module.path))
        })
        .collect();
    scan_modules(pid, expected_start_epoch_s, &watched, modules)
}

/// Whether a file lies directly in System32 or SysWOW64. The path comes out of
/// the target's own memory and the service opens it as LocalSystem, so nothing
/// that merely starts with the Windows directory (`..`) will do.
fn in_system_directory(path: &Path) -> bool {
    let (Some(root), Some(dir)) = (std::env::var_os("SystemRoot"), path.parent()) else {
        return false;
    };
    ["System32", "SysWOW64"].iter().any(|name| {
        dir.as_os_str()
            .eq_ignore_ascii_case(Path::new(&root).join(name))
    })
}

fn scan_modules(
    pid: u32,
    expected_start_epoch_s: Option<i64>,
    watched: &[&ProcessModule],
    modules: &[ProcessModule],
) -> Result<CodePatchScan, TmError> {
    let _debug_priv = acquire_debug_privilege();
    let process = open_process_verified(
        pid,
        th::PROCESS_QUERY_INFORMATION | th::PROCESS_VM_READ,
        expected_start_epoch_s,
    )?;
    let process = process.raw();
    let mut scan = CodePatchScan::default();
    for module in watched {
        match compare_module(process, module) {
            Some(changes) => {
                scan.compared += 1;
                for change in changes {
                    if scan.patches.len() == MAX_PATCHES {
                        scan.truncated = true;
                        break;
                    }
                    let address = module.base_address + u64::from(change.rva);
                    // The first bytes of a hook can equal the ones they
                    // replace; its jump then starts before the first change.
                    let entry = match &change.function {
                        Some((_, offset)) if *offset <= 4 => address - u64::from(*offset),
                        _ => address,
                    };
                    scan.patches.push(CodePatchInfo {
                        module: module.name.clone(),
                        address,
                        function: change.function,
                        target: follow_jump(process, entry, modules),
                    });
                }
            }
            None => scan.skipped.push(module.name.clone()),
        }
    }
    Ok(scan)
}

struct Change {
    rva: u32,
    function: Option<(String, u32)>,
}

/// The parts of a PE header this check needs.
struct PeHeader {
    pe32_plus: bool,
    timestamp: u32,
    image_base: u64,
    image_size: u32,
    /// (rva, size) of every executable section.
    code: Vec<(u32, u32)>,
    exports: (u32, u32),
}

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn parse_pe(head: &[u8]) -> Option<PeHeader> {
    const SECTION_EXECUTE: u32 = 0x2000_0000;
    if u16_at(head, 0)? != 0x5A4D {
        return None;
    }
    let pe = u32_at(head, 0x3C)? as usize;
    if u32_at(head, pe)? != 0x0000_4550 {
        return None;
    }
    let sections = usize::from(u16_at(head, pe + 6)?);
    let timestamp = u32_at(head, pe + 8)?;
    let optional = pe + 24;
    let pe32_plus = match u16_at(head, optional)? {
        0x20B => true,
        0x10B => false,
        _ => return None,
    };
    let (image_base, directories) = if pe32_plus {
        let low = u64::from(u32_at(head, optional + 24)?);
        let high = u64::from(u32_at(head, optional + 28)?);
        (high << 32 | low, optional + 112)
    } else {
        (u64::from(u32_at(head, optional + 28)?), optional + 96)
    };
    let table = optional + usize::from(u16_at(head, pe + 20)?);
    let mut code = Vec::new();
    for index in 0..sections {
        let section = table + index * 40;
        if u32_at(head, section + 36)? & SECTION_EXECUTE != 0 {
            code.push((u32_at(head, section + 12)?, u32_at(head, section + 8)?));
        }
    }
    Some(PeHeader {
        pe32_plus,
        timestamp,
        image_base,
        image_size: u32_at(head, optional + 56)?,
        code,
        exports: (u32_at(head, directories)?, u32_at(head, directories + 4)?),
    })
}

/// The changed places in the code of one module, or `None` when the process
/// does not run the file that is on disk, or not in a comparable form.
fn compare_module(process: HANDLE, module: &ProcessModule) -> Option<Vec<Change>> {
    let mut head = vec![0u8; PAGE_SIZE];
    if memory::read_process(process, module.base_address, &mut head) != head.len() {
        return None;
    }
    let live = parse_pe(&head)?;
    // A 32-bit process reports its system DLLs under System32.
    let mut path = PathBuf::from(&module.path);
    if !live.pe32_plus
        && let Some(root) = std::env::var_os("SystemRoot")
        && let Some(name) = Path::new(&module.path).file_name()
    {
        path = Path::new(&root).join("SysWOW64").join(name);
    }
    let view = ImageView::map(&path).ok()?;
    let mut file_head = vec![0u8; PAGE_SIZE];
    if view.read(0, &mut file_head) != file_head.len() {
        return None;
    }
    let file = parse_pe(&file_head)?;
    // An update replaced the file, or the loader had to move the image and
    // rewrote every address in it.
    if file.timestamp != live.timestamp
        || file.image_size != live.image_size
        || file.image_base != module.base_address
    {
        return None;
    }
    let mut changes: Vec<u32> = Vec::new();
    for &(rva, size) in &file.code {
        if !(rva as usize).is_multiple_of(PAGE_SIZE) || rva.checked_add(size)? > file.image_size {
            return None;
        }
        let pages = (size as usize).div_ceil(PAGE_SIZE);
        let private =
            memory::private_pages(process, module.base_address + u64::from(rva), pages).ok()?;
        for (page, _) in private.iter().enumerate().filter(|(_, private)| **private) {
            let offset = rva + (page * PAGE_SIZE) as u32;
            let mut live_page = [0u8; PAGE_SIZE];
            let mut file_page = [0u8; PAGE_SIZE];
            if memory::read_process(
                process,
                module.base_address + u64::from(offset),
                &mut live_page,
            ) != PAGE_SIZE
                || view.read(offset, &mut file_page) != PAGE_SIZE
            {
                return None;
            }
            changes.extend(
                changed_runs(&live_page, &file_page)
                    .into_iter()
                    .map(|start| offset + start as u32),
            );
        }
    }
    if changes.is_empty() {
        return Some(Vec::new());
    }
    let exports = read_exports(&view, &file).unwrap_or_default();
    Some(
        changes
            .into_iter()
            .map(|rva| Change {
                rva,
                function: nearest_export(&exports, rva),
            })
            .collect(),
    )
}

/// Where each run of differing bytes starts.
fn changed_runs(live: &[u8], file: &[u8]) -> Vec<usize> {
    let mut runs = Vec::new();
    let mut last: Option<usize> = None;
    for (index, (a, b)) in live.iter().zip(file).enumerate() {
        if a != b {
            if last.is_none_or(|last| index - last > PATCH_GAP) {
                runs.push(index);
            }
            last = Some(index);
        }
    }
    runs
}

/// The named exports of an image, by address.
fn read_exports(view: &ImageView, header: &PeHeader) -> Option<BTreeMap<u32, String>> {
    const MAX_EXPORTS: usize = 32 << 20;
    let (rva, size) = (header.exports.0, header.exports.1 as usize);
    if rva == 0 || size > MAX_EXPORTS {
        return None;
    }
    let mut data = vec![0u8; size];
    if view.read(rva, &mut data) != size {
        return None;
    }
    // The tables and the names lie inside the export directory.
    let at = |target: u32| target.checked_sub(rva).map(|offset| offset as usize);
    let functions = at(u32_at(&data, 28)?)?;
    let names = at(u32_at(&data, 32)?)?;
    let ordinals = at(u32_at(&data, 36)?)?;
    let mut exports = BTreeMap::new();
    for index in 0..u32_at(&data, 24)? as usize {
        let name = at(u32_at(&data, names + index * 4)?)?;
        let ordinal = usize::from(u16_at(&data, ordinals + index * 2)?);
        let function = u32_at(&data, functions + ordinal * 4)?;
        let text = data.get(name..)?.split(|byte| *byte == 0).next()?;
        exports
            .entry(function)
            .or_insert_with(|| String::from_utf8_lossy(text).into_owned());
    }
    Some(exports)
}

/// The export `rva` most likely belongs to. Far behind the last export it is
/// some internal function, and a name would mislead.
fn nearest_export(exports: &BTreeMap<u32, String>, rva: u32) -> Option<(String, u32)> {
    const NEAR: u32 = 64;
    let (start, name) = exports.range(..=rva).next_back()?;
    (rva - start <= NEAR).then(|| (name.clone(), rva - start))
}

/// Follow the jump a hook placed at `address`, through the small trampolines
/// hook libraries use, to the module it ends in.
fn follow_jump(process: HANDLE, address: u64, modules: &[ProcessModule]) -> PatchTarget {
    const MAX_HOPS: usize = 4;
    // The decoder knows x86 and x64 code only.
    if cfg!(not(target_arch = "x86_64")) {
        return PatchTarget::Unknown;
    }
    let owner = |address: u64| {
        modules.iter().find(|module| {
            address >= module.base_address && address - module.base_address < module.size_bytes
        })
    };
    let origin = owner(address).map(|module| module.base_address);
    let wide = origin.is_none_or(|base| is_64_bit_image(process, base));
    let mut at = address;
    for hop in 0..MAX_HOPS {
        let mut code = [0u8; 16];
        let read = memory::read_process(process, at, &mut code);
        let next = match decode_jump(&code[..read], at, wide) {
            Some(Jump::To(next)) => next,
            Some(Jump::Through(slot)) => {
                let next = if wide {
                    memory::read_process_value::<u64>(process, slot)
                } else {
                    memory::read_process_value::<u32>(process, slot).map(u64::from)
                };
                match next {
                    Some(next) => next,
                    None => return PatchTarget::Unknown,
                }
            }
            None if hop == 0 => return PatchTarget::Unknown,
            None => return PatchTarget::Outside(at),
        };
        match owner(next) {
            // A hop inside the patched DLL (hot-patch style) leads on.
            Some(module) if Some(module.base_address) != origin => {
                return PatchTarget::Module(module.path.clone());
            }
            _ => at = next,
        }
    }
    PatchTarget::Outside(at)
}

fn is_64_bit_image(process: HANDLE, base: u64) -> bool {
    let mut head = vec![0u8; PAGE_SIZE];
    memory::read_process(process, base, &mut head) != head.len()
        || parse_pe(&head).is_none_or(|header| header.pe32_plus)
}

#[derive(Debug, PartialEq, Eq)]
enum Jump {
    To(u64),
    /// Through a pointer stored at this address.
    Through(u64),
}

/// The x86/x64 jumps that hook libraries write.
fn decode_jump(code: &[u8], address: u64, wide: bool) -> Option<Jump> {
    let limit = |target: u64| {
        if wide {
            target
        } else {
            target & u64::from(u32::MAX)
        }
    };
    let relative = |offset: usize, length: u64| {
        let distance = u32_at(code, offset)?.cast_signed();
        Some(limit(
            address
                .wrapping_add(length)
                .wrapping_add_signed(i64::from(distance)),
        ))
    };
    match code {
        // jmp rel32
        [0xE9, ..] => relative(1, 5).map(Jump::To),
        // jmp rel8
        [0xEB, distance, ..] => Some(Jump::To(limit(
            address
                .wrapping_add(2)
                .wrapping_add_signed(i64::from(distance.cast_signed())),
        ))),
        // jmp [rip+disp32], or jmp [address] in 32-bit code
        [0xFF, 0x25, ..] if wide => relative(2, 6).map(Jump::Through),
        [0xFF, 0x25, ..] => u32_at(code, 2).map(|slot| Jump::Through(u64::from(slot))),
        // mov rax, imm64; jmp rax
        [0x48, 0xB8, ..] if wide && code.get(10..12) == Some(&[0xFF, 0xE0]) => {
            let low = u64::from(u32_at(code, 2)?);
            let high = u64::from(u32_at(code, 6)?);
            Some(Jump::To(high << 32 | low))
        }
        // push imm32; ret
        [0x68, ..] if !wide && code.get(5) == Some(&0xC3) => {
            u32_at(code, 1).map(|target| Jump::To(u64::from(target)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str, path: &str, base: u64, size: u64) -> ProcessModule {
        ProcessModule {
            name: name.into(),
            path: path.into(),
            base_address: base,
            size_bytes: size,
        }
    }

    fn block(entries: &[&str]) -> Vec<u8> {
        let mut units: Vec<u16> = Vec::new();
        for entry in entries {
            units.extend(entry.encode_utf16());
            units.push(0);
        }
        units.push(0);
        units.extend("COR_PROFILER=behind the end\0".encode_utf16());
        units.iter().flat_map(|unit| unit.to_le_bytes()).collect()
    }

    #[test]
    fn only_loader_variables_leave_the_environment() {
        let found = loader_variables(&block(&[
            r"=C:=C:\",
            "API_TOKEN=placeholder",
            "cor_enable_profiling=1",
            r"COR_PROFILER_PATH=C:\p.dll",
            "CORECLR_ENABLE_PROFILING=0",
            "NODE_OPTIONS=",
            r"Path=C:\Windows",
        ]));
        assert_eq!(
            found,
            [
                ("cor_enable_profiling".to_string(), "1".to_string()),
                ("COR_PROFILER_PATH".to_string(), r"C:\p.dll".to_string()),
            ]
        );
    }

    #[test]
    fn the_environment_of_a_child_is_read() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // `pause` without input would end at once; an open pipe keeps it.
        for shell in [r"System32\cmd.exe", r"SysWOW64\cmd.exe"] {
            let root = std::env::var("SystemRoot").expect("SystemRoot");
            let shell = Path::new(&root).join(shell);
            if !shell.exists() {
                continue;
            }
            let mut child = std::process::Command::new(&shell)
                .args(["/d", "/c", "pause"])
                .env("DOTNET_STARTUP_HOOKS", r"C:\hook.dll")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .expect("spawn child");
            // The 32-bit block exists once the loader has run.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let found = loop {
                match loader_environment(child.id(), None) {
                    Ok(found) if !found.is_empty() => break Some(found),
                    _ if std::time::Instant::now() >= deadline => break None,
                    _ => std::thread::yield_now(),
                }
            };
            let _ = child.kill();
            let _ = child.wait();
            let found = found.expect("the environment is readable");
            assert!(
                found.contains(&("DOTNET_STARTUP_HOOKS".into(), r"C:\hook.dll".into())),
                "{}: {found:?}",
                shell.display()
            );
        }
    }

    #[test]
    fn manifests_resolve_their_library() {
        let layers = parse_manifest(
            r"C:\Overlay\vk\layer.json",
            r#"{"file_format_version":"1.0.0","layer":{"name":"VK_LAYER_X",
                "description":"X","library_path":"..\\bin/x64.dll"}}"#,
        )
        .expect("a valid manifest");
        assert_eq!(layers[0].name, "VK_LAYER_X");
        assert_eq!(layers[0].library, r"C:\Overlay\bin\x64.dll");
        assert_eq!(layer_library(r"C:\a\b.json", "bare.dll"), "bare.dll");
        assert_eq!(layer_library(r"C:\a\b.json", r"D:\x\y.dll"), r"D:\x\y.dll");
        assert_eq!(parse_manifest("m", "{}"), None);
        assert_eq!(parse_manifest("m", "not json"), None);
    }

    #[test]
    fn runtimes_and_products_are_recognised_by_file_name() {
        let none = Path::new(r"Z:\missing\app.exe");
        let clr = [module("CLRJIT.dll", r"C:\x\clrjit.dll", 0, 1)];
        assert_eq!(jit_runtime(&clr, none), Some(".NET"));
        assert_eq!(jit_runtime(&[], none), None);
        assert_eq!(
            jit_runtime(&[], Path::new(r"Z:\missing\node.exe")),
            Some("V8 (Node.js)")
        );
        assert_eq!(known_product("DiscordHook64.DLL"), Some("Discord"));
        assert_eq!(known_product("other.dll"), None);
    }

    #[test]
    fn hook_jumps_decode() {
        let at = 0x7FF0_0000_1000u64;
        assert_eq!(
            decode_jump(&[0xE9, 0xFB, 0x0F, 0, 0], at, true),
            Some(Jump::To(at + 0x1000))
        );
        assert_eq!(decode_jump(&[0xEB, 0xF9], at, true), Some(Jump::To(at - 5)));
        assert_eq!(
            decode_jump(&[0xFF, 0x25, 0x10, 0, 0, 0], at, true),
            Some(Jump::Through(at + 0x16))
        );
        assert_eq!(
            decode_jump(&[0xFF, 0x25, 0x10, 0x20, 0, 0], 0x40_0000, false),
            Some(Jump::Through(0x2010))
        );
        assert_eq!(
            decode_jump(&[0x48, 0xB8, 1, 2, 3, 4, 5, 6, 7, 0, 0xFF, 0xE0], at, true),
            Some(Jump::To(0x0007_0605_0403_0201))
        );
        assert_eq!(
            decode_jump(&[0x68, 1, 2, 3, 4, 0xC3], 0x40_0000, false),
            Some(Jump::To(0x0403_0201))
        );
        assert_eq!(decode_jump(&[0x90, 0x90], at, true), None);
        assert_eq!(decode_jump(&[0xE9, 1], at, true), None, "cut short");
    }

    #[test]
    fn only_files_right_in_the_system_directories_are_opened() {
        let root = std::env::var("SystemRoot").expect("SystemRoot");
        for (path, expected) in [
            (r"system32\NTDLL.dll", true),
            (r"SysWOW64\ntdll.dll", true),
            (r"..\Users\Public\ntdll.dll", false),
            (r"System32\..\Temp\ntdll.dll", false),
            (r"Temp\ntdll.dll", false),
        ] {
            let path = format!(r"{root}\{path}");
            assert_eq!(in_system_directory(Path::new(&path)), expected, "{path}");
        }
    }

    /// Every check answers in its own kind, and refuses a recycled PID.
    #[test]
    fn probes_answer_in_kind_and_check_the_identity() {
        use super::super::etw::TraceRole;
        let pid = std::process::id();
        for probe in [
            InfluenceProbe::Memory,
            InfluenceProbe::Debugger,
            InfluenceProbe::Breakpoints,
            InfluenceProbe::CodePatches,
            InfluenceProbe::Environment,
        ] {
            let answer = run_probe(TraceRole::App, pid, None, probe).expect("own process");
            assert_eq!(answer.probe(), probe);
            assert!(run_probe(TraceRole::App, pid, Some(1), probe).is_err());
        }
        assert!(run_probe(TraceRole::App, pid, Some(1), InfluenceProbe::Handles).is_err());
    }

    #[test]
    fn changed_bytes_group_into_patches() {
        let file = [0u8; 100];
        let mut live = file;
        live[10] = 1;
        live[14] = 1;
        live[60] = 1;
        assert_eq!(changed_runs(&live, &file), [10, 60]);
        assert!(changed_runs(&file, &file).is_empty());
    }

    /// Patch a function of this process the way a hook does and find it.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_hooked_export_is_found_with_its_target() {
        use crate::win::win32::module::Library;
        use windows::Win32::System::Memory::{
            PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, VirtualProtect,
        };
        // Nothing in this process calls it, so no thread can run the patch.
        let library = Library::load_system("avrt.dll").expect("a DLL Windows ships");
        let address = library
            .address_of(c"AvRtCreateThreadOrderingGroupExW")
            .expect("export");
        let pid = std::process::id();
        let modules = super::super::process_ops::list_process_modules(pid, None).expect("modules");
        let target = modules
            .iter()
            .find(|module| module.name.eq_ignore_ascii_case("avrt.dll"))
            .expect("loaded");
        let scan = || scan_modules(pid, None, &[target], &modules).expect("scan");
        let before = scan();
        assert_eq!(before.compared, 1, "skipped: {:?}", before.skipped);
        assert!(before.patches.is_empty(), "{:?}", before.patches);

        let kernel = modules
            .iter()
            .find(|module| module.name.eq_ignore_ascii_case("kernel32.dll"))
            .expect("loaded");
        let mut patch = [0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xE0];
        patch[2..10].copy_from_slice(&(kernel.base_address + 0x1000).to_le_bytes());
        let mut saved = [0u8; 12];
        let write = |bytes: &[u8; 12]| {
            let mut old = PAGE_PROTECTION_FLAGS(0);
            // SAFETY: the bytes lie in the code of a loaded DLL, are made
            // writable for the copy, and nothing executes them.
            unsafe {
                VirtualProtect(address as *const _, 12, PAGE_EXECUTE_READWRITE, &mut old)
                    .expect("unprotect");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, 12);
                VirtualProtect(address as *const _, 12, old, &mut old).expect("protect");
            }
        };
        assert_eq!(
            memory::read_process(api::GetCurrentProcess(), address as u64, &mut saved),
            12
        );
        write(&patch);
        let after = scan();
        write(&saved);
        let restored = scan();

        assert_eq!(after.patches.len(), 1, "{:?}", after.patches);
        let found = &after.patches[0];
        assert!(found.address - address as u64 <= 2, "{found:?}");
        // Identical functions share one address, so compare that and not the name.
        let (name, _) = found.function.as_ref().expect("an export");
        let name = std::ffi::CString::new(name.as_str()).expect("a name");
        assert_eq!(library.address_of(&name), Some(address));
        assert_eq!(found.target, PatchTarget::Module(kernel.path.clone()));
        assert!(
            restored.patches.is_empty(),
            "a private page with the original bytes is not a patch"
        );
    }

    /// Put a handle to one child into another and find it there, with its
    /// rights.
    #[test]
    fn a_memory_handle_held_by_another_process_is_found() {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::CommandExt;
        use windows::Win32::Foundation::DuplicateHandle;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if crate::in_agent_sandbox() {
            eprintln!("skipping: the handle table is refused in the agent sandbox");
            return;
        }
        let spawn = || {
            std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "pause"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .expect("spawn child")
        };
        let (mut target, mut holder) = (spawn(), spawn());
        let before = handles_to(target.id(), None);
        let rights = th::PROCESS_VM_READ | th::PROCESS_VM_WRITE;
        let mut planted = HANDLE::default();
        // SAFETY: both child handles are open and `planted` is a live output.
        // The value belongs to the holder, which closes it when it ends.
        let duplicated = unsafe {
            DuplicateHandle(
                api::GetCurrentProcess(),
                HANDLE(target.as_raw_handle()),
                HANDLE(holder.as_raw_handle()),
                &mut planted,
                rights.0,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
        };
        let after = handles_to(target.id(), None);
        for child in [&mut target, &mut holder] {
            let _ = child.kill();
            let _ = child.wait();
        }
        duplicated.expect("plant a handle");
        let (before, _) = before.expect("handle table");
        assert!(!before.contains_key(&holder.id()), "{before:?}");
        let (after, _) = after.expect("handle table");
        let access = after.get(&holder.id()).expect("the holder is found");
        assert_eq!(access & rights.0, rights.0);
    }
}
