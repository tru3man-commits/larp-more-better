//! AMD-only bridge to a user-supplied OpenRR 0.2.3 D3D12 runtime (ABI 4).
//!
//! Runtime validation is separate from per-context kernel readiness. The caller
//! must supply an FSR fallback for unavailable frames, preserve command-list and
//! allocator lifecycle notifications, and hold each context through GPU completion.
//! See `docs/openrr-backend.md` for staging and validation requirements.

use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;
use windows::core::Interface;

const OK: i32 = 0;
const BUSY: i32 = -5;
const BACKEND_D3D12: u32 = 1;
const STATE_READY: u32 = 1;
const FRAME_RESET: u32 = 1;
const FRAME_HW_DEPTH: u32 = 2;
const FRAME_DEPTH_INVERTED: u32 = 4;
const FRAME_MV_JITTERED: u32 = 8;
const FRAME_ROUGHNESS_PACKED: u32 = 16;
const EDIT_OFF: u32 = 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    resource: *mut c_void,
    state: u32,
    x: u32,
    y: u32,
}

impl Texture {
    const fn absent() -> Self {
        Self {
            resource: std::ptr::null_mut(),
            state: 0,
            x: 0,
            y: 0,
        }
    }

    fn new(resource: *mut c_void, state: u32) -> Self {
        Self {
            resource,
            state,
            x: 0,
            y: 0,
        }
    }
}

#[repr(C)]
struct CreateInfo {
    size: u32,
    mode: u32,
    device: *mut c_void,
    max_render_width: u32,
    max_render_height: u32,
    output_width: u32,
    output_height: u32,
    dlssd_path: *const u16,
    cache_dir: *const u16,
    data_dir: *const u16,
    log_path: *const u16,
    backend: u32,
    vk_device: *const c_void,
    compiler: u32,
}

#[repr(C)]
pub(crate) struct Frame {
    size: u32,
    flags: u32,
    render_width: u32,
    render_height: u32,
    jitter_x: f32,
    jitter_y: f32,
    mv_scale_x: f32,
    mv_scale_y: f32,
    world_to_view: [[f32; 4]; 4],
    view_to_clip: [[f32; 4]; 4],
    color: Texture,
    diffuse_albedo: Texture,
    specular_albedo: Texture,
    normals: Texture,
    roughness: Texture,
    depth: Texture,
    motion: Texture,
    specular_hit_distance: Texture,
    specular_ray_direction_hit_distance: Texture,
    output: Texture,
    transparency_layer: Texture,
    transparency_opacity: Texture,
    disocclusion_mask: Texture,
    sss_guide: Texture,
    disocclusion_mask_scale: f32,
    responsivity_mask: Texture,
    color_before_transparency: Texture,
    depth_of_field_guide: Texture,
    specular_motion: Texture,
    transparency_motion: Texture,
}

#[repr(C)]
struct Info {
    size: u32,
    state: u32,
    mode: u32,
    frames: u32,
    gpu_ms_last: f32,
    gpu_ms_average: f32,
    render_width: u32,
    render_height: u32,
    output_width: u32,
    output_height: u32,
    weights_source: [c_char; 260],
    message: [c_char; 256],
    backend: u32,
    backend_message: [c_char; 124],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Api {
    abi_version: u32,
    check: Option<unsafe extern "C" fn(*const c_void, *const u16) -> i32>,
    create: Option<unsafe extern "C" fn(*const CreateInfo, *mut *mut c_void) -> i32>,
    destroy: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    set_mode: Option<unsafe extern "C" fn(*mut c_void, u32) -> i32>,
    record_inputs: Option<
        unsafe extern "C" fn(*mut c_void, *const Frame, *mut c_void, *mut *mut c_void) -> i32,
    >,
    enqueue: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32>,
    record_output: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32>,
    cancel: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    get_info: Option<unsafe extern "C" fn(*mut c_void, *mut Info) -> i32>,
    get_last_error: Option<unsafe extern "C" fn(*mut c_char, u32) -> i32>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Api2 {
    v1: Api,
    prepare_denoised:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void) -> i32>,
    enqueue_network:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut u32) -> i32>,
    enqueue_post: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, u32) -> i32>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Api3 {
    v2: Api2,
    get_hop_timing: Option<unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> i32>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Api4 {
    v3: Api3,
    get_backend: Option<unsafe extern "C" fn(*mut c_void, *mut u32) -> i32>,
    record: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const Frame,
            *mut c_void,
            u32,
            *mut c_void,
            *mut *mut c_void,
        ) -> i32,
    >,
    record_post: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, u32) -> i32>,
}

#[derive(Clone, Copy)]
struct Lifecycle {
    list_reset: unsafe extern "C" fn(*mut c_void, *mut c_void),
    list_released: unsafe extern "C" fn(*mut c_void),
    allocator_reset: unsafe extern "C" fn(*mut c_void),
    allocator_released: unsafe extern "C" fn(*mut c_void),
}

struct Module(usize);

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: this handle owns the reference returned by LoadLibraryExW.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0 as _) };
    }
}

struct Runtime {
    _module: Module,
    api: Api4,
    lifecycle: Lifecycle,
    dlssd_path: PathBuf,
    data_dir: PathBuf,
}

unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

fn runtime_dll() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate LARP: {e}"))?;
    let dir = exe.parent().ok_or("cannot locate executable directory")?;
    let override_path = std::env::var_os("LARP_OPENRR_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    larp_settings_core::pipeline::resolve_openrr_runtime(dir, override_path.as_deref())
        .ok_or_else(|| "OpenRR runtime DLL and opennr-rr/shaders layout is missing".to_owned())
}

fn model_path() -> Result<PathBuf, String> {
    crate::dlss::model_folders()
        .into_iter()
        .map(|dir| PathBuf::from(dir).join("nvngx_dlssd.dll"))
        .find(|path| path.is_file())
        .ok_or_else(|| "OpenRR requires a supported user-provided nvngx_dlssd.dll".to_owned())
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn load_runtime() -> Result<Runtime, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};
    let dll = runtime_dll()?.canonicalize()
        .map_err(|e| format!("cannot resolve OpenRR runtime DLL: {e}"))?;
    let dir = dll.parent().ok_or("OpenRR DLL has no parent directory")?;
    // ABI 4 takes the data root, not its shaders subdirectory (as in the local smoke harness).
    let data_dir = dir.join("opennr-rr");
    let data = data_dir.join("shaders");
    if !dll.is_file() {
        return Err(format!("OpenRR runtime is missing: {}", dll.display()));
    }
    if !data.is_dir() {
        return Err(format!("OpenRR shader data is missing: {}", data.display()));
    }
    let dlssd_path = model_path()?
        .canonicalize()
        .map_err(|e| format!("cannot resolve OpenRR model DLL: {e}"))?;
    let dll_wide = wide(&dll);
    // SAFETY: the absolute path is NUL-terminated and the loader searches only this DLL's directory and system paths.
    let module = unsafe {
        LoadLibraryExW(
            dll_wide.as_ptr(),
            std::ptr::null_mut(),
            0x0000_0100 | 0x0000_1000,
        )
    };
    if module.is_null() {
        return Err(format!("cannot load OpenRR runtime: {}", dll.display()));
    }
    let owned_module = Module(module as usize);
    // SAFETY: the module is live and the export name is NUL-terminated.
    let get_api = unsafe { GetProcAddress(module, c"OnrRrGetApi".as_ptr().cast()) }
        .ok_or_else(|| "OpenRR runtime has no OnrRrGetApi export".to_owned())?;
    // SAFETY: OpenRR exports this function with the declared C ABI.
    let get_api: unsafe extern "C" fn(u32, *mut Api) -> i32 =
        unsafe { std::mem::transmute(get_api) };
    // SAFETY: zero is a valid initial value for this C API table; ABI 4 fills the declared prefix.
    let mut api: Api4 = unsafe { std::mem::zeroed() };
    // SAFETY: the table is writable for the full ABI 4 layout.
    let result = unsafe { get_api(4, (&mut api.v3.v2.v1) as *mut Api) };
    if result != OK || api.v3.v2.v1.abi_version != 4 {
        return Err(format!("OpenRR ABI 4 is unavailable ({result})"));
    }
    validate_api(&api)?;
    let lifecycle = Lifecycle {
        // SAFETY: the module is live and each export is declared by the OpenRR header.
        list_reset: unsafe {
            std::mem::transmute(
                GetProcAddress(module, c"OnrRrNotifyD3d12ListReset".as_ptr().cast())
                    .ok_or("OpenRR has no D3D12 list-reset hook")?,
            )
        },
        // SAFETY: the module is live and each export is declared by the OpenRR header.
        list_released: unsafe {
            std::mem::transmute(
                GetProcAddress(module, c"OnrRrNotifyD3d12ListReleased".as_ptr().cast())
                    .ok_or("OpenRR has no D3D12 list-release hook")?,
            )
        },
        // SAFETY: the module is live and each export is declared by the OpenRR header.
        allocator_reset: unsafe {
            std::mem::transmute(
                GetProcAddress(module, c"OnrRrNotifyD3d12AllocatorReset".as_ptr().cast())
                    .ok_or("OpenRR has no D3D12 allocator-reset hook")?,
            )
        },
        // SAFETY: the module is live and each export is declared by the OpenRR header.
        allocator_released: unsafe {
            std::mem::transmute(
                GetProcAddress(module, c"OnrRrNotifyD3d12AllocatorReleased".as_ptr().cast())
                    .ok_or("OpenRR has no D3D12 allocator-release hook")?,
            )
        },
    };
    let host = crate::host::host().ok_or_else(|| "the D3D12 host is unavailable".to_owned())?;
    if !host.is_amd() {
        return Err("OpenRR is restricted to AMD adapters".to_owned());
    }
    let luid = unsafe { host.device.GetAdapterLuid() };
    let dlssd_wide = wide(&dlssd_path);
    let check = api.v3.v2.v1.check.ok_or("OpenRR ABI table has no Check")?;
    // SAFETY: the adapter LUID and DLL path are valid for the duration of the check.
    let checked = unsafe {
        check(
            (&luid as *const windows::Win32::Foundation::LUID).cast(),
            dlssd_wide.as_ptr(),
        )
    };
    if checked != OK {
        return Err(format!(
            "OpenRR rejected the adapter or model DLL ({checked})"
        ));
    }
    Ok(Runtime {
        _module: owned_module,
        api,
        lifecycle,
        dlssd_path,
        data_dir,
    })
}

fn validate_api(api: &Api4) -> Result<(), String> {
    let v1 = &api.v3.v2.v1;
    for (name, present) in [
        ("Check", v1.check.is_some()),
        ("Create", v1.create.is_some()),
        ("Destroy", v1.destroy.is_some()),
        ("GetInfo", v1.get_info.is_some()),
        ("GetBackend", api.get_backend.is_some()),
        ("Record", api.record.is_some()),
    ] {
        if !present {
            return Err(format!("OpenRR ABI table has no {name}"));
        }
    }
    Ok(())
}

pub fn prepare() -> Result<String, String> {
    let host = crate::host::host().ok_or_else(|| "the D3D12 host is unavailable".to_owned())?;
    if !host.is_amd() {
        return Err("OpenRR is AMD-only".to_owned());
    }
    match RUNTIME.get_or_init(load_runtime) {
        Ok(runtime) => Ok(format!(
            "OpenRR 0.2.3 D3D12 runtime validated ({})",
            runtime.dlssd_path.display()
        )),
        Err(why) => Err(why.clone()),
    }
}

pub(crate) fn ready() -> bool {
    RUNTIME.get().is_some_and(Result::is_ok)
}

pub(crate) fn notify_list_reset(list: *mut c_void, allocator: *mut c_void) {
    if let Some(Ok(runtime)) = RUNTIME.get() {
        // SAFETY: called immediately after a successful D3D12 list create/reset with its live allocator.
        unsafe { (runtime.lifecycle.list_reset)(list, allocator) };
    }
}

pub(crate) fn notify_list_released(list: *mut c_void) {
    if let Some(Ok(runtime)) = RUNTIME.get() {
        // SAFETY: called immediately before releasing the last host reference to this command list.
        unsafe { (runtime.lifecycle.list_released)(list) };
    }
}

pub(crate) fn notify_allocator_reset(allocator: *mut c_void) {
    if let Some(Ok(runtime)) = RUNTIME.get() {
        // SAFETY: called immediately after a successful reset of this live allocator.
        unsafe { (runtime.lifecycle.allocator_reset)(allocator) };
    }
}

pub(crate) fn notify_allocator_released(allocator: *mut c_void) {
    if let Some(Ok(runtime)) = RUNTIME.get() {
        // SAFETY: called immediately before releasing the last host reference to this allocator.
        unsafe { (runtime.lifecycle.allocator_released)(allocator) };
    }
}

#[derive(Debug)]
pub(crate) enum RecordError {
    Unavailable(String),
    Failed(String),
}

/// Writable runtime state belongs to the executable, not the runtime DLL or AppData.
/// Refuse context creation if it cannot be kept local; null ABI paths select external defaults.
fn prepare_storage(exe_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    use std::fs::{OpenOptions, create_dir_all, remove_file};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static PROBE_ID: AtomicU64 = AtomicU64::new(0);

    let cache = exe_dir.join("cache/openrr");
    let logs = exe_dir.join("logs");
    let log = logs.join("openrr.log");
    let failed = |path: &Path, e| format!("OpenRR local storage {} is unavailable: {e}", path.display());
    create_dir_all(&cache).map_err(|e| failed(&cache, e))?;
    create_dir_all(&logs).map_err(|e| failed(&logs, e))?;
    // Existing directories may be read-only. Test cache writes without truncating any cache entry.
    let probe = cache.join(format!(".write-probe-{}-{}", std::process::id(), PROBE_ID.fetch_add(1, Relaxed)));
    let file = OpenOptions::new().write(true).create_new(true).open(&probe).map_err(|e| failed(&cache, e))?;
    drop(file);
    remove_file(&probe).map_err(|e| failed(&probe, e))?;
    let file = OpenOptions::new().create(true).append(true).open(&log).map_err(|e| failed(&log, e))?;
    drop(file);
    Ok((cache, log))
}

pub(crate) struct Context {
    handle: usize,
    runtime: &'static Runtime,
    gap: Mutex<bool>,
    // Keep all ABI path strings alive until Destroy, including asynchronous initialization.
    _paths: [Vec<u16>; 4],
}

unsafe impl Send for Context {}
unsafe impl Sync for Context {}

impl Context {
    pub(crate) fn create(max_render: [u32; 2], output: [u32; 2]) -> Result<Self, String> {
        let Some(Ok(runtime)) = RUNTIME.get() else {
            return Err("OpenRR runtime is not prepared".to_owned());
        };
        let host = crate::host::host().ok_or_else(|| "the D3D12 host is unavailable".to_owned())?;
        if !host.is_amd() {
            return Err("OpenRR is restricted to AMD adapters".to_owned());
        }
        let exe = std::env::current_exe().map_err(|e| format!("cannot locate LARP: {e}"))?;
        let exe_dir = exe.parent().ok_or("cannot locate executable directory")?;
        let (cache, log) = prepare_storage(exe_dir)?;
        let paths = [wide(&runtime.dlssd_path), wide(&cache), wide(&runtime.data_dir), wide(&log)];
        let info = CreateInfo {
            size: std::mem::size_of::<CreateInfo>() as u32,
            mode: 0,
            device: host.device.as_raw(),
            max_render_width: max_render[0],
            max_render_height: max_render[1],
            output_width: output[0],
            output_height: output[1],
            dlssd_path: paths[0].as_ptr(),
            cache_dir: paths[1].as_ptr(),
            data_dir: paths[2].as_ptr(),
            log_path: paths[3].as_ptr(),
            backend: BACKEND_D3D12,
            vk_device: std::ptr::null(),
            compiler: 0,
        };
        let create = runtime
            .api
            .v3
            .v2
            .v1
            .create
            .ok_or("OpenRR ABI table has no Create")?;
        let mut handle = std::ptr::null_mut();
        // SAFETY: the device and create-info pointers remain valid for the call; runtime retains its own state.
        let result = unsafe { create(&info, &mut handle) };
        if result != OK || handle.is_null() {
            return Err(format!("OpenRR context creation failed ({result})"));
        }
        Ok(Self {
            handle: handle as usize,
            runtime,
            gap: Mutex::new(true),
            _paths: paths,
        })
    }

    pub(crate) fn missed(&self) {
        *self.gap.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    pub(crate) fn record(
        &self,
        mut frame: Frame,
        list: &ID3D12GraphicsCommandList,
    ) -> Result<bool, RecordError> {
        let mut gap = self.gap.lock().unwrap_or_else(|e| e.into_inner());
        if *gap {
            frame.flags |= FRAME_RESET;
        }
        *gap = true;
        let handle = self.handle as *mut c_void;
        let get_backend = self.runtime.api.get_backend.expect("validated GetBackend");
        let mut backend = u32::MAX;
        // SAFETY: a live runtime context and writable backend output.
        if unsafe { get_backend(handle, &mut backend) } != OK || backend != BACKEND_D3D12 {
            return Err(RecordError::Unavailable(
                "OpenRR is not using its D3D12 backend".to_owned(),
            ));
        }
        let get_info = self
            .runtime
            .api
            .v3
            .v2
            .v1
            .get_info
            .expect("validated GetInfo");
        let record = self.runtime.api.record.expect("validated Record");
        // OpenRR 0.2.3 prepares its network INSIDE Record. Waiting for READY
        // here would deadlock every new context in BUILDING forever.
        let result = record_network(
            || {
                let mut job = std::ptr::null_mut();
                // SAFETY: frame resources and the open list remain live through recording.
                unsafe { record(handle, &frame, list.as_raw(), EDIT_OFF, std::ptr::null_mut(), &mut job) }
            },
            || {
                // SAFETY: integers, floats and byte arrays have valid zero representations.
                let mut info: Info = unsafe { std::mem::zeroed() };
                info.size = std::mem::size_of::<Info>() as u32;
                // SAFETY: live context and writable full info structure.
                let result = unsafe { get_info(handle, &mut info) };
                if result == OK { Ok(info.state) } else { Err(result) }
            },
        );
        if result.is_ok() { *gap = false; }
        result.map(|()| frame.flags & FRAME_RESET != 0)
    }
}

fn record_network(record: impl FnOnce() -> i32, mut state: impl FnMut() -> Result<u32, i32>) -> Result<(), RecordError> {
    // BUILDING (0) must enter Record: that call initializes the prepared network.
    // A context that already failed is unavailable BEFORE touching the list.
    if !matches!(state(), Ok(0 | STATE_READY)) {
        return Err(RecordError::Unavailable("OpenRR context is unavailable before Record".to_owned()));
    }
    record_result(record())?;
    match state() {
        Ok(STATE_READY) => Ok(()),
        // ABI 4 D3D12 successful Record restores all supplied resource states,
        // including its color-only BUILDING path. That completed pass may be
        // overwritten by FSR, unlike a non-BUSY FAILED Record.
        Ok(_) => Err(RecordError::Unavailable("OpenRR recorded color-only while its network builds".to_owned())),
        Err(code) => Err(RecordError::Failed(format!("OpenRR post-Record GetInfo failed ({code})"))),
    }
}

fn record_result(result: i32) -> Result<(), RecordError> {
    match result {
        OK => Ok(()),
        BUSY => Err(RecordError::Unavailable(
            "OpenRR recording slots are busy".to_owned(),
        )),
        other => Err(RecordError::Failed(format!(
            "OpenRR Record failed ({other})"
        ))),
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Some(destroy) = self.runtime.api.v3.v2.v1.destroy {
            // SAFETY: this context owns the handle and Drop runs once.
            let _ = unsafe { destroy(self.handle as *mut c_void) };
        }
    }
}

pub(crate) fn frame(
    render: [u32; 2],
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    matrices: &[[[f32; 4]; 4]; 2],
    reset: bool,
    depth_inverted: bool,
    vectors_jittered: bool,
    color: *mut c_void,
    albedo: *mut c_void,
    specular: *mut c_void,
    normals: *mut c_void,
    hit_distance: *mut c_void,
    depth: *mut c_void,
    motion: *mut c_void,
    output: *mut c_void,
) -> Frame {
    let mut flags = FRAME_HW_DEPTH | FRAME_ROUGHNESS_PACKED;
    if reset {
        flags |= FRAME_RESET;
    }
    if depth_inverted {
        flags |= FRAME_DEPTH_INVERTED;
    }
    if vectors_jittered {
        flags |= FRAME_MV_JITTERED;
    }
    Frame {
        size: std::mem::size_of::<Frame>() as u32,
        flags,
        render_width: render[0],
        render_height: render[1],
        jitter_x: jitter[0],
        jitter_y: jitter[1],
        mv_scale_x: mv_scale[0],
        mv_scale_y: mv_scale[1],
        world_to_view: matrices[0],
        view_to_clip: matrices[1],
        color: Texture::new(color, 0x40),
        diffuse_albedo: Texture::new(albedo, 0xC0),
        specular_albedo: Texture::new(specular, 0xC0),
        normals: Texture::new(normals, 0xC0),
        roughness: Texture::absent(),
        depth: Texture::new(depth, 0x40),
        motion: Texture::new(motion, 0x40),
        specular_hit_distance: Texture::new(hit_distance, 0xC0),
        specular_ray_direction_hit_distance: Texture::absent(),
        output: Texture::new(output, 0x8),
        transparency_layer: Texture::absent(),
        transparency_opacity: Texture::absent(),
        disocclusion_mask: Texture::absent(),
        sss_guide: Texture::absent(),
        disocclusion_mask_scale: 0.0,
        responsivity_mask: Texture::absent(),
        color_before_transparency: Texture::absent(),
        depth_of_field_guide: Texture::absent(),
        specular_motion: Texture::absent(),
        transparency_motion: Texture::absent(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_stays_beside_executable_and_preserves_existing_files() {
        let root = std::env::temp_dir().join(format!("larp-openrr-storage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let exe_dir = root.join("install");
        let (cache, log) = prepare_storage(&exe_dir).unwrap();
        assert_eq!(cache, exe_dir.join("cache/openrr"));
        assert_eq!(log, exe_dir.join("logs/openrr.log"));
        assert!(cache.is_dir());
        assert!(log.is_file());
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
        std::fs::write(cache.join("existing.cache"), b"cache").unwrap();
        std::fs::write(&log, b"existing log").unwrap();
        assert_eq!(prepare_storage(&exe_dir).unwrap(), (cache.clone(), log.clone()));
        assert_eq!(std::fs::read(cache.join("existing.cache")).unwrap(), b"cache");
        assert_eq!(std::fs::read(&log).unwrap(), b"existing log");
        assert!(!exe_dir.join("opennr-rr").exists()); // Shader data remains with the loaded DLL.
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn storage_failure_never_falls_back_to_external_defaults() {
        let root = std::env::temp_dir().join(format!("larp-openrr-storage-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("cache"), b"blocked").unwrap();
        assert!(prepare_storage(&root).unwrap_err().contains("local storage"));
        std::fs::remove_file(root.join("cache")).unwrap();
        std::fs::write(root.join("logs"), b"blocked").unwrap();
        assert!(prepare_storage(&root).is_err());
        std::fs::remove_file(root.join("logs")).unwrap();
        std::fs::create_dir_all(root.join("logs/openrr.log")).unwrap();
        assert!(prepare_storage(&root).is_err());
        std::fs::remove_dir(root.join("logs/openrr.log")).unwrap();
        let (_, log) = prepare_storage(&root).unwrap();
        let mut permissions = std::fs::metadata(&log).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&log, permissions).unwrap();
        assert!(prepare_storage(&root).is_err());
        let mut permissions = std::fs::metadata(&log).unwrap().permissions();
        permissions.set_readonly(false);
        std::fs::set_permissions(&log, permissions).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn abi_layout_matches_the_64_bit_c_header() {
        assert_eq!(std::mem::size_of::<Texture>(), 24);
        assert_eq!(std::mem::size_of::<CreateInfo>(), 88);
        assert_eq!(std::mem::offset_of!(CreateInfo, backend), 64);
        assert_eq!(std::mem::offset_of!(Frame, color), 160);
        assert_eq!(std::mem::offset_of!(Frame, responsivity_mask), 504);
        assert_eq!(std::mem::size_of::<Frame>(), 624);
        assert_eq!(std::mem::size_of::<Info>(), 684);
        assert_eq!(std::mem::size_of::<Api4>(), 144);
    }

    #[test]
    fn api_without_required_entrypoints_is_rejected() {
        // SAFETY: Option<extern fn> has a valid null representation.
        let mut api: Api4 = unsafe { std::mem::zeroed() };
        assert!(validate_api(&api).unwrap_err().contains("Check"));
        unsafe extern "C" fn check(_: *const c_void, _: *const u16) -> i32 {
            OK
        }
        unsafe extern "C" fn create(_: *const CreateInfo, _: *mut *mut c_void) -> i32 {
            OK
        }
        unsafe extern "C" fn destroy(_: *mut c_void) -> i32 {
            OK
        }
        unsafe extern "C" fn info(_: *mut c_void, _: *mut Info) -> i32 {
            OK
        }
        unsafe extern "C" fn backend(_: *mut c_void, _: *mut u32) -> i32 {
            OK
        }
        unsafe extern "C" fn record(
            _: *mut c_void,
            _: *const Frame,
            _: *mut c_void,
            _: u32,
            _: *mut c_void,
            _: *mut *mut c_void,
        ) -> i32 {
            OK
        }
        api.v3.v2.v1.check = Some(check);
        assert!(validate_api(&api).unwrap_err().contains("Create"));
        api.v3.v2.v1.create = Some(create);
        assert!(validate_api(&api).unwrap_err().contains("Destroy"));
        api.v3.v2.v1.destroy = Some(destroy);
        assert!(validate_api(&api).unwrap_err().contains("GetInfo"));
        api.v3.v2.v1.get_info = Some(info);
        assert!(validate_api(&api).unwrap_err().contains("GetBackend"));
        api.get_backend = Some(backend);
        assert!(validate_api(&api).unwrap_err().contains("Record"));
        api.record = Some(record);
        assert!(validate_api(&api).is_ok());
    }

    #[test]
    fn building_context_enters_record_before_checking_readiness() {
        let state = std::cell::Cell::new(0);
        assert!(record_network(|| { state.set(STATE_READY); OK }, || Ok(state.get())).is_ok());
        assert_eq!(state.get(), STATE_READY);
        assert!(matches!(record_network(|| OK, || Ok(0)), Err(RecordError::Unavailable(_))));
        assert!(matches!(record_network(|| panic!("preflight must stop failed contexts"), || Ok(2)), Err(RecordError::Unavailable(_))));
        let mut queried = 0;
        assert!(matches!(record_network(|| OK, || { queried += 1; if queried == 1 { Ok(0) } else { Err(-1) } }), Err(RecordError::Failed(_))));
        let mut queried = 0;
        assert!(matches!(record_network(|| -2, || { queried += 1; assert_eq!(queried, 1); Ok(0) }), Err(RecordError::Failed(_))));
    }

    #[test]
    fn only_busy_is_a_safe_retry_after_record_was_called() {
        assert!(record_result(OK).is_ok());
        assert!(matches!(
            record_result(BUSY),
            Err(RecordError::Unavailable(_))
        ));
        for code in [-1, -2, -3, -4, 1] {
            assert!(matches!(record_result(code), Err(RecordError::Failed(_))));
        }
    }

    #[test]
    fn frame_preserves_signed_normals_and_jittered_motion_contract() {
        let frame = frame(
            [1280, 720], [0.0, 0.0], [1280.0, -720.0],
            &[[[0.0; 4]; 4]; 2], false, false, true,
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
            std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(),
            std::ptr::null_mut(), std::ptr::null_mut(),
        );
        assert_ne!(frame.flags & FRAME_MV_JITTERED, 0);
        assert_ne!(frame.flags & FRAME_ROUGHNESS_PACKED, 0);
        // rrdecode emits signed XYZ normals, not [0, 1]-encoded normals.
        assert_eq!(frame.flags & (1 << 5), 0);
        assert_eq!(frame.flags & (FRAME_RESET | FRAME_DEPTH_INVERTED), 0);
        assert_eq!([frame.mv_scale_x, frame.mv_scale_y], [1280.0, -720.0]);
        assert!(frame.specular_hit_distance.resource.is_null());
        assert!(frame.roughness.resource.is_null());
    }

    #[test]
    fn frame_maps_guide_resources_and_camera_flags() {
        let matrices = [[[1.0; 4]; 4], [[2.0; 4]; 4]];
        let frame = frame(
            [1920, 1080],
            [0.25, -0.25],
            [1.0, -1.0],
            &matrices,
            true,
            true,
            false,
            1usize as *mut _,
            2usize as *mut _,
            3usize as *mut _,
            4usize as *mut _,
            5usize as *mut _,
            6usize as *mut _,
            7usize as *mut _,
            8usize as *mut _,
        );
        assert_eq!(
            frame.flags & (FRAME_HW_DEPTH | FRAME_DEPTH_INVERTED | FRAME_RESET),
            FRAME_HW_DEPTH | FRAME_DEPTH_INVERTED | FRAME_RESET
        );
        assert_eq!(frame.color.resource as usize, 1);
        assert_eq!(frame.output.resource as usize, 8);
        assert_eq!(frame.view_to_clip, matrices[1]);
        assert_eq!(frame.flags & FRAME_ROUGHNESS_PACKED, FRAME_ROUGHNESS_PACKED);
        assert_eq!(frame.flags & (1 << 5), 0);
        assert_eq!(frame.flags & FRAME_MV_JITTERED, 0);
        assert_eq!([frame.render_width, frame.render_height], [1920, 1080]);
        assert_eq!([frame.jitter_x, frame.jitter_y], [0.25, -0.25]);
        assert_eq!([frame.mv_scale_x, frame.mv_scale_y], [1.0, -1.0]);
        assert_eq!(frame.diffuse_albedo.resource as usize, 2);
        assert_eq!(frame.specular_albedo.resource as usize, 3);
        assert_eq!(frame.normals.resource as usize, 4);
        assert_eq!(frame.specular_hit_distance.resource as usize, 5);
        assert_eq!(frame.depth.resource as usize, 6);
        assert_eq!(frame.motion.resource as usize, 7);
        assert_eq!(frame.color.state, 0x40);
        assert_eq!(frame.normals.state, 0xC0);
        assert_eq!(frame.output.state, 0x8);
        assert!(frame.roughness.resource.is_null());
        assert_eq!(frame.world_to_view, matrices[0]);
    }
}
