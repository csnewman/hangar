//! A display that shows nothing: the guest's desktop is drawn by its own
//! compositor and reached over VNC, and the GPU device needs a display to
//! exist. A scanout the guest sets up anyway is given a frame to draw into,
//! one per scanout, which is never shown.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::null;

use krun_display::{
    DisplayBackend, DisplayBackendBasicFramebuffer, DisplayBackendError, DisplayBackendNew,
    DisplayBasicFramebufferVtable, DisplayFeatures, DisplayVtable, IntoDisplayBackend,
    MAX_DISPLAYS, Rect, ResourceFormat,
};

struct Unseen {
    frames: Vec<Vec<u8>>,
}

impl DisplayBackendNew<()> for Unseen {
    fn new(_: Option<&()>) -> Self {
        Unseen {
            frames: vec![Vec::new(); MAX_DISPLAYS],
        }
    }
}

impl DisplayBackendBasicFramebuffer for Unseen {
    fn configure_scanout(
        &mut self,
        scanout: u32,
        _display_width: u32,
        _display_height: u32,
        width: u32,
        height: u32,
        _format: ResourceFormat,
    ) -> Result<(), DisplayBackendError> {
        let frame = self
            .frames
            .get_mut(scanout as usize)
            .ok_or(DisplayBackendError::InvalidScanoutId)?;
        *frame = vec![0; (width as usize * height as usize * 4).max(1)];
        Ok(())
    }

    fn disable_scanout(&mut self, _scanout: u32) -> Result<(), DisplayBackendError> {
        Ok(())
    }

    fn alloc_frame(&mut self, scanout: u32) -> Result<(u32, &mut [u8]), DisplayBackendError> {
        match self.frames.get_mut(scanout as usize) {
            Some(f) if !f.is_empty() => Ok((0, f.as_mut_slice())),
            _ => Err(DisplayBackendError::InvalidScanoutId),
        }
    }

    fn present_frame(
        &mut self,
        _scanout: u32,
        _frame: u32,
        _damage: Option<&Rect>,
    ) -> Result<(), DisplayBackendError> {
        Ok(())
    }
}

/// The C vtable over Unseen that libkrun calls: a basic framebuffer, with
/// no dma-buf import.
impl IntoDisplayBackend<()> for Unseen {
    fn into_display_backend(_userdata: Option<&()>) -> DisplayBackend<'_> {
        extern "C" fn create_fn(
            instance: *mut *mut c_void,
            _userdata: *const c_void,
            _reserved: *const c_void,
        ) -> i32 {
            assert!(!instance.is_null());
            // SAFETY: libkrun passes where to put the instance.
            unsafe { *(instance as *mut *mut Unseen) = Box::into_raw(Box::new(Unseen::new(None))) };
            0
        }

        extern "C" fn destroy_fn(instance: *mut c_void) -> i32 {
            // SAFETY: the instance create_fn made, which libkrun destroys once.
            drop(unsafe { Box::from_raw(instance as *mut Unseen) });
            0
        }

        fn unseen(instance: *mut c_void) -> &'static mut Unseen {
            assert!(!instance.is_null());
            // SAFETY: the instance create_fn made, which libkrun uses from one
            // thread at a time.
            unsafe { &mut *(instance as *mut Unseen) }
        }

        fn code(result: Result<(), DisplayBackendError>) -> i32 {
            match result {
                Ok(()) => 0,
                Err(e) => e as i32,
            }
        }

        extern "C" fn configure_scanout_fn(
            instance: *mut c_void,
            scanout: u32,
            display_width: u32,
            display_height: u32,
            width: u32,
            height: u32,
            format: u32,
        ) -> i32 {
            let Ok(format) = ResourceFormat::try_from(format) else {
                return DisplayBackendError::InvalidParam as i32;
            };
            code(unseen(instance).configure_scanout(
                scanout,
                display_width,
                display_height,
                width,
                height,
                format,
            ))
        }

        extern "C" fn disable_scanout_fn(instance: *mut c_void, scanout: u32) -> i32 {
            code(unseen(instance).disable_scanout(scanout))
        }

        extern "C" fn alloc_frame_fn(
            instance: *mut c_void,
            scanout: u32,
            buffer: *mut *mut u8,
            buffer_size: *mut usize,
        ) -> i32 {
            match unseen(instance).alloc_frame(scanout) {
                Ok((frame, bytes)) => {
                    // SAFETY: libkrun passes where to put the frame's buffer.
                    unsafe {
                        *buffer_size = bytes.len();
                        *buffer = bytes.as_mut_ptr();
                    }
                    frame as i32
                }
                Err(e) => e as i32,
            }
        }

        extern "C" fn present_frame_fn(
            instance: *mut c_void,
            scanout: u32,
            frame: u32,
            damage: *const Rect,
        ) -> i32 {
            // SAFETY: libkrun passes no damage or a whole Rect.
            let damage = unsafe { damage.as_ref() };
            code(unseen(instance).present_frame(scanout, frame, damage))
        }

        DisplayBackend {
            create_userdata: null(),
            create_userdata_lifetime: PhantomData,
            features: DisplayFeatures::BASIC_FRAMEBUFFER.bits(),
            create_fn: Some(create_fn),
            vtable: DisplayVtable {
                basic_framebuffer: DisplayBasicFramebufferVtable {
                    destroy: Some(destroy_fn),
                    configure_scanout: Some(configure_scanout_fn),
                    present_frame: Some(present_frame_fn),
                    alloc_frame: Some(alloc_frame_fn),
                    disable_scanout: Some(disable_scanout_fn),
                    import_dmabuf: None,
                    unref_dmabuf: None,
                    configure_scanout_dmabuf: None,
                    present_dmabuf: None,
                },
            },
        }
    }
}

/// The display backend the GPU device is given.
pub fn backend() -> Result<krun::DisplayBackend, String> {
    let b = Unseen::into_display_backend(None);
    // SAFETY: b is a whole krun_display::DisplayBackend, which new copies.
    unsafe {
        krun::DisplayBackend::new(
            (&b as *const krun_display::DisplayBackend).cast(),
            std::mem::size_of_val(&b),
        )
    }
    .map_err(|e| format!("the GPU's display: {e}"))
}
