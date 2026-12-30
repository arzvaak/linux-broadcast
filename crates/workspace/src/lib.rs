//! Experimental glibc audit module for our single-GPU AFX worker only.
//! Keep the loader callbacks allocation-free. Never look up libraries inside
//! them. The worker retains the CUDA driver for the life of its AFX instance.
#![cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"))]
use std::{
    ffi::{CStr, c_char},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::*},
};

type Lookup = unsafe extern "C" fn(*const c_char, *mut usize, i32, u64, *mut i32) -> i32;
type Allocate = unsafe extern "C" fn(*mut u64, usize) -> i32;
type Managed = unsafe extern "C" fn(*mut u64, usize, u32) -> i32;
type Advise = unsafe extern "C" fn(u64, usize, i32, i32) -> i32;
type Free = unsafe extern "C" fn(u64) -> i32;
static LOOKUP: AtomicUsize = AtomicUsize::new(0);
static ALLOCATE: AtomicUsize = AtomicUsize::new(0);
static CLAIMED: AtomicBool = AtomicBool::new(false);

// Publish each original function before its wrapper can be called. If a
// different driver instance appears, leave its bindings alone.
fn bind(slot: &AtomicUsize, addr: usize, wrapper: usize) -> usize {
    if addr == 0 || addr == wrapper {
        return addr;
    }
    match slot.compare_exchange(0, addr, AcqRel, Acquire) {
        Err(old) if old != addr => addr,
        _ => wrapper,
    }
}

#[unsafe(no_mangle)]
extern "C" fn la_version(version: u32) -> u32 {
    if version >= 2 { 2 } else { 0 }
}

#[unsafe(no_mangle)]
extern "C" fn la_objopen(_: *mut libc::c_void, _: libc::c_long, _: *mut usize) -> u32 {
    3 // LA_FLG_BINDTO | LA_FLG_BINDFROM
}

#[unsafe(no_mangle)]
unsafe extern "C" fn la_symbind64(
    symbol: *const libc::Elf64_Sym,
    _: u32,
    _: *mut usize,
    _: *mut usize,
    _: *mut u32,
    name: *const c_char,
) -> usize {
    // SAFETY: rtld provides a valid ELF symbol and terminated name for this call.
    let (addr, name) = unsafe { ((*symbol).st_value as usize, CStr::from_ptr(name)) };
    if name == c"cuGetProcAddress_v2" {
        bind(&LOOKUP, addr, lookup as *const () as usize)
    } else {
        addr
    }
}

unsafe extern "C" fn lookup(
    name: *const c_char,
    out: *mut usize,
    version: i32,
    flags: u64,
    status: *mut i32,
) -> i32 {
    // SAFETY: installed only for the v2 ABI. Preserve the driver's output
    // and status for failed lookups, other symbols and unknown ABI versions.
    unsafe {
        let original: Lookup = std::mem::transmute(LOOKUP.load(Acquire));
        let rc = original(name, out, version, flags, status);
        if rc == 0 && !out.is_null() && *out != 0 && !name.is_null() {
            match (CStr::from_ptr(name).to_bytes(), version) {
                // The runtime obtains a second lookup table via the first.
                (b"cuGetProcAddress", 12000) => *out = lookup as *const () as usize,
                (b"cuMemAlloc", 3020) => {
                    *out = bind(&ALLOCATE, *out, allocate as *const () as usize)
                }
                _ => {}
            }
        }
        rc
    }
}

fn expected(effect: &[u8], bytes: usize) -> bool {
    matches!(
        (effect, bytes),
        (b"noise" | b"room_echo", 847_708_160)
            | (b"noise_room_echo", 458_756_096)
            | (b"bnr2", 480_542_720)
    )
}

unsafe extern "C" fn allocate(out: *mut u64, bytes: usize) -> i32 {
    // SAFETY: bind published the CUDA v2 allocator before returning this
    // wrapper. The driver owns all pointers and handles cuMemFree for both
    // kinds of allocation. Never reduce the requested byte count.
    unsafe {
        let original: Allocate = std::mem::transmute(ALLOCATE.load(Acquire));
        // BNR 2.0 first requests a 2,457,602-byte auxiliary buffer.
        // Only the first other large allocation during model construction is
        // eligible. A changed order or a different size disables the hook.
        if bytes < 1_000_000 || bytes == 2_457_602 || CLAIMED.swap(true, AcqRel) || out.is_null() {
            return original(out, bytes);
        }
        let tail = broadcast_policy::workspace_tail(bytes as u64);
        // The parent sets this once before exec. Neither the worker nor
        // this module modifies the environment after process startup.
        let effect = libc::getenv(c"BROADCAST_WORKSPACE_EFFECT".as_ptr());
        if tail == 0 || effect.is_null() || !expected(CStr::from_ptr(effect).to_bytes(), bytes) {
            return original(out, bytes);
        }
        let get: Lookup = std::mem::transmute(LOOKUP.load(Acquire));
        let resolve = |name: &CStr, version| {
            let mut addr = 0;
            if get(name.as_ptr(), &mut addr, version, 0, std::ptr::null_mut()) == 0 {
                addr
            } else {
                0
            }
        };
        let managed = resolve(c"cuMemAllocManaged", 6000);
        let advise = resolve(c"cuMemAdvise", 8000);
        let free = resolve(c"cuMemFree", 3020);
        if managed == 0 || advise == 0 || free == 0 {
            return original(out, bytes);
        }
        let managed: Managed = std::mem::transmute(managed);
        let advise: Advise = std::mem::transmute(advise);
        let free: Free = std::mem::transmute(free);
        let mut ptr = 0;
        if managed(&mut ptr, bytes, 1 /* CU_MEM_ATTACH_GLOBAL */) != 0 {
            return original(out, bytes);
        }
        // Only advise the cold tail. The GPU faults in the hot prefix on
        // first use. CUDA_VISIBLE_DEVICES exposes the selected GPU as 0.
        let start = ptr + (bytes as u64 - tail);
        const PREFER: i32 = 3;
        const ACCESSED_BY: i32 = 5;
        const CPU: i32 = -1;
        if advise(start, tail as usize, PREFER, CPU) != 0
            || advise(start, tail as usize, ACCESSED_BY, 0) != 0
        {
            let rc = free(ptr);
            if rc != 0 {
                return rc;
            }
            return original(out, bytes);
        }
        *out = ptr;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_effect_and_size_only() {
        assert!(expected(b"noise", 847_708_160));
        assert!(expected(b"room_echo", 847_708_160));
        assert!(expected(b"bnr2", 480_542_720));
        assert!(expected(b"noise_room_echo", 458_756_096));
        assert!(!expected(b"studio_voice", 847_708_160));
        assert!(!expected(b"noise", 458_756_096));
        assert!(!expected(b"noise", 847_708_159));
    }
    #[test]
    fn bindings_preserve_another_driver_and_ignore_null() {
        let slot = AtomicUsize::new(0);
        assert_eq!(bind(&slot, 0, 22), 0);
        assert_eq!(bind(&slot, 11, 22), 22);
        assert_eq!(bind(&slot, 11, 22), 22);
        assert_eq!(bind(&slot, 33, 22), 33);
        assert_eq!(slot.load(Acquire), 11);
    }
}
