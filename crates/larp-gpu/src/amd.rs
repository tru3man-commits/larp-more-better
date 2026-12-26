use std::ffi::c_void;
use std::sync::{
    OnceLock,
    atomic::{AtomicI32, Ordering::Relaxed},
};
use windows::core::Interface;
unsafe extern "C" {
    fn amd_tick(d: *mut c_void) -> i32;
    fn amd_mark(kind: i32) -> i32;
    fn amd_new(d: *mut c_void, s: *mut c_void) -> usize;
    fn amd_free(m: usize);
    fn amd_flip(m: usize, s: *mut c_void, b: *mut c_void, id: u64, ns: u32, k: i32) -> i32;
}
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ANTILAG2").as_deref() == Ok("1"))
}
pub fn tick() {
    static LAST: AtomicI32 = AtomicI32::new(1);
    if !enabled() || LAST.load(Relaxed) < 0 {
        return;
    }
    if let Some(h) = crate::host::host().filter(|h| h.is_amd()) {
        let hr = unsafe { amd_tick(h.device.as_raw()) };
        if LAST.swap(hr, Relaxed) != hr {
            if hr == 0 {
                tracing::info!("AMD AntiLag2 Update succeeded");
            } else {
                tracing::warn!(hr, "AMD AntiLag2 Update failed");
            }
        }
    }
}
pub fn mark(kind: i32) {
    if !enabled() {
        return;
    }
    static LAST: [AtomicI32; 3] = [const { AtomicI32::new(1) }; 3];
    let hr = unsafe { amd_mark(kind) };
    if LAST[kind as usize].swap(hr, Relaxed) != hr {
        tracing::info!(kind, hr, "AMD AntiLag2 marker");
    }
}
pub struct Meter {
    ptr: usize,
    status: AtomicI32,
    accepted: std::sync::atomic::AtomicU64,
}
impl Drop for Meter {
    fn drop(&mut self) {
        unsafe { amd_free(self.ptr) }
    }
}
impl Meter {
    pub fn new(host: &crate::host::Host, s: *mut c_void) -> Self {
        let ptr = if host.is_amd() && std::env::var("LARP_AMD_PACER").as_deref() == Ok("1") {
            unsafe { amd_new(host.device.as_raw(), s) }
        } else {
            0
        };
        if host.is_amd() {
            tracing::info!(available = ptr != 0, "AMD FlipMeter");
        }
        Self {
            ptr,
            status: AtomicI32::new(-99),
            accepted: std::sync::atomic::AtomicU64::new(u64::MAX),
        }
    }
    pub fn take_pair(&self, id: u64) -> bool {
        id != u64::MAX && self.accepted.swap(u64::MAX, Relaxed) == id
    }
    pub fn submit(&self, s: *mut c_void, b: *mut c_void, id: u64, ns: u32, k: i32) {
        if self.ptr == 0 {
            return;
        }
        let result = unsafe { amd_flip(self.ptr, s, b, id, ns, k) };
        self.accepted
            .store(if result == 0 && k == 1 { id } else { u64::MAX }, Relaxed);
        if self.status.swap(result, Relaxed) != result {
            tracing::info!(result, id, "AMD FlipMeter status");
        }
    }
}
