//! Only the offline comparison loads the old Linux Broadcast LADSPA plugin.
//! See ladspa.h for the C layout. Unused callbacks are nullable pointers.
use anyhow::{Context, Result, ensure};
use libloading::Library;
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::path::Path;
use std::ptr::NonNull;

type Handle = *mut c_void;

#[repr(C)]
struct Descriptor {
    id: c_ulong,
    label: *const c_char,
    properties: c_int,
    name: *const c_char,
    maker: *const c_char,
    copyright: *const c_char,
    ports: c_ulong,
    descriptors: *const c_int,
    names: *const *const c_char,
    hints: *const c_void,
    implementation: *mut c_void,
    instantiate: unsafe extern "C" fn(*const Self, c_ulong) -> Handle,
    connect: unsafe extern "C" fn(Handle, c_ulong, *mut f32),
    activate: Option<unsafe extern "C" fn(Handle)>,
    run: unsafe extern "C" fn(Handle, c_ulong),
    run_adding: *const c_void,
    set_gain: *const c_void,
    deactivate: *const c_void,
    cleanup: unsafe extern "C" fn(Handle),
}

pub struct Legacy {
    descriptor: NonNull<Descriptor>,
    handle: NonNull<c_void>,
    _library: Library,
}

impl Legacy {
    pub fn load(path: &Path) -> Result<Self> {
        // SAFETY: The supplied trusted v0.2.1 binary exports the LADSPA ABI
        // above with non-null instantiate, connect, run and cleanup.
        unsafe {
            let library = Library::new(path)?;
            let descriptor = library
                .get::<unsafe extern "C" fn(c_ulong) -> *const Descriptor>(b"ladspa_descriptor")?;
            let descriptor =
                NonNull::new(descriptor(0).cast_mut()).context("No LADSPA descriptor")?;
            let desc = descriptor.as_ref();
            ensure!(
                desc.id == 41089 && desc.ports == 3,
                "Unexpected LADSPA plugin"
            );
            let handle = NonNull::new((desc.instantiate)(desc, 48000))
                .context("LADSPA instantiate failed")?;
            if let Some(activate) = desc.activate {
                activate(handle.as_ptr());
            }
            Ok(Self {
                descriptor,
                handle,
                _library: library,
            })
        }
    }

    pub fn process(&mut self, input: &mut [f32], output: &mut [f32], mut intensity: f32) {
        assert_eq!(input.len(), output.len());
        // SAFETY: The legacy plugin accesses the three ports only during run.
        // Reconnect before each invocation; both slices cover the entire block.
        unsafe {
            let desc = self.descriptor.as_ref();
            let instance = self.handle.as_ptr();
            (desc.connect)(instance, 0, input.as_mut_ptr());
            (desc.connect)(instance, 1, output.as_mut_ptr());
            (desc.connect)(instance, 2, &mut intensity);
            (desc.run)(instance, input.len() as c_ulong);
        }
    }
}

impl Drop for Legacy {
    fn drop(&mut self) {
        // SAFETY: The library is still loaded, and this instance is unique.
        unsafe {
            (self.descriptor.as_ref().cleanup)(self.handle.as_ptr());
        }
    }
}
