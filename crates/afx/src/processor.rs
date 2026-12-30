//! The ABI here follows the Linux NVIDIA Audio Effects 2.1 nvAudioEffects.h.
//! All functions return an NvAFX_Status (zero on success).
use super::{Config, Effect, Gpu, SAMPLE_RATE, SDK_LIB, validate_intensity};
use anyhow::{Context, Result, ensure};
use libloading::os::unix::{Library, RTLD_GLOBAL, RTLD_NOW};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{self, NonNull};

type Handle = *mut c_void;
type Key = *const c_char;
type Create = unsafe extern "C" fn(Key, *mut Handle) -> c_int;
type Unary = unsafe extern "C" fn(Handle) -> c_int;
type SetU32 = unsafe extern "C" fn(Handle, Key, u32) -> c_int;
type GetU32 = unsafe extern "C" fn(Handle, Key, *mut u32) -> c_int;
type SetFloat = unsafe extern "C" fn(Handle, Key, f32) -> c_int;
type SetList = unsafe extern "C" fn(Handle, Key, *mut Key, u32) -> c_int;
type Reset = unsafe extern "C" fn(Handle, *mut c_char, c_int) -> c_int;
type Run = unsafe extern "C" fn(Handle, *mut *const f32, *mut *mut f32, u32, u32) -> c_int;

fn check(status: c_int, operation: &str) -> Result<()> {
    ensure!(
        status == 0,
        "NVIDIA AFX {operation} failed with status {status}"
    );
    Ok(())
}

/// Owns one effect and its shared libraries. The handle is confined to the
/// creating thread. Drop destroys it before unloading AFX and its dependencies.
pub struct Processor {
    handle: NonNull<c_void>,
    config: Config,
    sdk: Sdk,
}

struct Sdk {
    create: Create,
    set_u32: SetU32,
    get_u32: GetU32,
    set_list: SetList,
    load: Unary,
    run: Run,
    reset: Reset,
    set_float: SetFloat,
    destroy: Unary,
    _sdk: Library,
    _plugin: Library,
    _fft: Library,
}

impl Sdk {
    fn open(root: &Path) -> Result<Self> {
        let cuda = root.join("external/cuda/lib");
        // SAFETY: Load trusted SDK libraries with their declared C signatures.
        // The feature plugins resolve TensorRT and cuFFT through the global scope.
        // Resolve every required symbol before creating any effect.
        unsafe {
            let plugin = Library::open(
                Some(cuda.join("libnvinfer_plugin.so.10")),
                RTLD_NOW | RTLD_GLOBAL,
            )?;
            let fft = Library::open(Some(cuda.join("libcufft.so.11")), RTLD_NOW | RTLD_GLOBAL)?;
            let sdk = Library::open(Some(root.join(SDK_LIB)), RTLD_NOW)?;
            Ok(Self {
                create: *sdk.get(b"NvAFX_CreateEffect")?,
                destroy: *sdk.get(b"NvAFX_DestroyEffect")?,
                set_u32: *sdk.get(b"NvAFX_SetU32")?,
                get_u32: *sdk.get(b"NvAFX_GetU32")?,
                set_list: *sdk.get(b"NvAFX_SetStringList")?,
                set_float: *sdk.get(b"NvAFX_SetFloat")?,
                load: *sdk.get(b"NvAFX_Load")?,
                reset: *sdk.get(b"NvAFX_Reset")?,
                run: *sdk.get(b"NvAFX_Run")?,

                _sdk: sdk,
                _plugin: plugin,
                _fft: fft,
            })
        }
    }
}

impl Processor {
    /// CUDA device zero must be the selected GPU in this worker's environment.
    pub fn load(root: &Path, gpu: &Gpu, config: Config) -> Result<Self> {
        config.validate()?;
        let path = config.effect.model_path(root, gpu.architecture);
        let model = path
            .canonicalize()
            .with_context(|| format!("Resolve AFX model {}", path.display()))?;
        let model = CString::new(model.as_os_str().as_bytes())?;
        let sdk = Sdk::open(root)?;
        let mut handle = ptr::null_mut();
        // SAFETY: The selector is static and handle is a writable out-parameter.
        check(
            unsafe { (sdk.create)(config.effect.selector().as_ptr(), &mut handle) },
            "create effect",
        )?;
        let mut processor = Self {
            handle: NonNull::new(handle).context("NVIDIA AFX created a null effect")?,
            config,
            sdk,
        };
        let set = |key: &CStr, value| {
            // SAFETY: Live effect and NUL-terminated parameter name.
            check(
                unsafe { (processor.sdk.set_u32)(handle, key.as_ptr(), value) },
                key.to_str()?,
            )
        };
        // Retain CUDA device 0. The SDK's automatic GPU selector rejects GeForce.
        set(c"use_default_gpu", 0)?;
        set(c"input_sample_rate", SAMPLE_RATE)?;
        set(c"num_streams", 1)?;
        if config.effect == Effect::Bnr2 {
            set(c"effect_version", 2)?;
        }
        if config.vad && config.effect.supports_vad() {
            set(c"enable_vad", 1)?;
        }
        let samples = config.frame_samples() as u32;
        set(c"num_samples_per_input_frame", samples)?;
        let mut path = model.as_ptr();
        // SAFETY: The one-element list and model string live through loading.
        check(
            unsafe { (processor.sdk.set_list)(handle, c"model_path".as_ptr(), &mut path, 1) },
            "set model",
        )?;
        check(unsafe { (processor.sdk.load)(handle) }, "load model")?;

        // Run receives no output capacity. Reject unexpected SDK geometries
        // before passing any Rust buffers across the FFI boundary.
        for (key, expected) in [
            (c"num_input_channels", 1),
            (c"num_output_channels", 1),
            (c"num_samples_per_input_frame", samples),
            (c"num_samples_per_output_frame", samples),
        ] {
            let mut value = 0;
            // SAFETY: Live effect, static key and writable u32.
            check(
                unsafe { (processor.sdk.get_u32)(handle, key.as_ptr(), &mut value) },
                key.to_str()?,
            )?;
            ensure!(
                value == expected,
                "Unexpected AFX {key:?}: expected {expected}, got {value}"
            );
        }
        processor.set_intensity(config.intensity)?;
        Ok(processor)
    }

    /// Ask the SDK to reset this stream on its next processing call.
    pub fn reset(&mut self) -> Result<()> {
        let mut selected: c_char = 1;
        // SAFETY: NvAFX_Bool is char, and the bitmap has one entry for
        // the only configured stream. The SDK consumes it synchronously.
        check(
            unsafe { (self.sdk.reset)(self.handle.as_ptr(), &mut selected, 1) },
            "reset stream",
        )
    }

    /// Studio Voice has no intensity control and ignores valid updates.
    pub fn set_intensity(&mut self, value: f32) -> Result<()> {
        validate_intensity(value)?;
        if self.config.effect.supports_intensity() {
            // SAFETY: Exclusive access to a loaded effect. Static key.
            check(
                unsafe {
                    (self.sdk.set_float)(self.handle.as_ptr(), c"intensity_ratio".as_ptr(), value)
                },
                "set intensity",
            )?;
        }
        Ok(())
    }

    /// Process exactly one frame. No Rust allocation on the success path.
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> Result<()> {
        let samples = self.config.frame_samples();
        ensure!(
            input.len() == samples && output.len() == samples,
            "Expected {samples} samples per AFX buffer"
        );
        let mut src = input.as_ptr();
        let mut dst = output.as_mut_ptr();
        // SAFETY: One channel each, non-aliasing slices with the exact verified
        // frame sizes. NvAFX_Run is synchronous and does not retain pointers.
        check(
            unsafe { (self.sdk.run)(self.handle.as_ptr(), &mut src, &mut dst, samples as u32, 1) },
            "process frame",
        )
    }
}

impl Drop for Processor {
    fn drop(&mut self) {
        // SAFETY: Sole owner of the effect. The libraries are still loaded.
        unsafe {
            (self.sdk.destroy)(self.handle.as_ptr());
        }
    }
}
