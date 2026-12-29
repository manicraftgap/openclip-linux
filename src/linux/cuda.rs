//! The way from OpenGL to NVENC on an NVIDIA card, without RAM between them. CUDA sees the two textures of card.rs and copies
//! them into a picture that belongs to the encoder.
//!
//! `libcuda.so.1` comes with the driver, so the program opens it when it runs. The names, types and numbers are those of
//! `cuda.h`. The steps are the ones of OBS (`nvenc-opengl.c`).

use crate::av;
use crate::nv12::{Picture, Place};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::io::{Error, Result};

type Pointer = *mut c_void;

const HOST: c_uint = 1;
const DEVICE: c_uint = 2;
const ARRAY: c_uint = 3;

/// `CUDA_MEMCPY2D`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Copy2 {
    from: Side,
    to: Side,
    width: usize,
    height: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Side {
    x: usize,
    y: usize,
    kind: c_uint,
    host: Pointer,
    device: u64,
    array: Pointer,
    pitch: usize,
}

const NOWHERE: Side = Side { x: 0, y: 0, kind: 0, host: std::ptr::null_mut(), device: 0, array: std::ptr::null_mut(), pitch: 0 };

macro_rules! functions {
    ($($name:ident = $symbol:literal ($($of:ty),*);)*) => {
        struct Functions {
            $($name: unsafe extern "C" fn($($of),*) -> c_int,)*
        }
        impl Functions {
            /// Safe when `lib` is the library of CUDA: the types below are the ones of its header.
            unsafe fn load(lib: Pointer) -> Result<Functions> {
                Ok(Functions { $($name: {
                    let p = libc::dlsym(lib, $symbol.as_ptr());
                    if p.is_null() {
                        return Err(Error::other(format!("CUDA has no {}", $symbol.to_string_lossy())));
                    }
                    std::mem::transmute::<Pointer, unsafe extern "C" fn($($of),*) -> c_int>(p)
                },)* })
            }
        }
    };
}

functions! {
    init = c"cuInit" (c_uint);
    error_name = c"cuGetErrorName" (c_int, *mut *const c_char);
    push = c"cuCtxPushCurrent_v2" (Pointer);
    pop = c"cuCtxPopCurrent_v2" (*mut Pointer);
    finish = c"cuCtxSynchronize" ();
    copy = c"cuMemcpy2D_v2" (*const Copy2);
    gl_devices = c"cuGLGetDevices_v2" (*mut c_uint, *mut c_int, c_uint, c_uint);
    gl_register = c"cuGraphicsGLRegisterImage" (*mut Pointer, c_uint, c_uint, c_uint);
    unregister = c"cuGraphicsUnregisterResource" (Pointer);
    map = c"cuGraphicsMapResources" (c_uint, *mut Pointer, Pointer);
    unmap = c"cuGraphicsUnmapResources" (c_uint, *mut Pointer, Pointer);
    array = c"cuGraphicsSubResourceGetMappedArray" (*mut Pointer, Pointer, c_uint, c_uint);
}

pub struct Cuda {
    f: Functions,
    /// The card, as FFmpeg opened it. The encoder works in the same context.
    pub device: av::Buffer,
    context: Pointer,
}

/// The two textures, as CUDA knows them.
pub struct Textures([Pointer; 2]);

/// While this lives, the calls go to the context of the encoder.
struct Inside<'a>(&'a Cuda);

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.f.pop)(&mut std::ptr::null_mut()) };
    }
}

fn check(f: &Functions, what: &str, r: c_int) -> Result<()> {
    if r == 0 {
        return Ok(());
    }
    let mut name = std::ptr::null();
    let name = unsafe {
        match (f.error_name)(r, &mut name) {
            0 if !name.is_null() => CStr::from_ptr(name).to_string_lossy().into_owned(),
            _ => r.to_string(),
        }
    };
    Err(Error::other(format!("{what}: {name}")))
}

impl Cuda {
    /// For the card of the OpenGL context that this thread has now. An error: it is not one from NVIDIA, for example.
    pub fn new() -> Result<Cuda> {
        // The first name also works on NixOS once FFmpeg has the library. The other one is its place there.
        let lib = [c"libcuda.so.1", c"/run/opengl-driver/lib/libcuda.so.1"].into_iter().map(|n| unsafe { libc::dlopen(n.as_ptr(), libc::RTLD_NOW) }).find(|p| !p.is_null());
        let f = unsafe { Functions::load(lib.ok_or_else(|| Error::other("there is no libcuda.so.1"))?)? };
        check(&f, "CUDA", unsafe { (f.init)(0) })?;
        let (mut n, mut id) = (0, 0);
        check(&f, "the card of OpenGL", unsafe { (f.gl_devices)(&mut n, &mut id, 1, 1) })?;
        if n == 0 {
            return Err(Error::other("CUDA does not know the card of OpenGL"));
        }
        let device = av::Buffer::nvidia(id)?;
        let context = device.context();
        Ok(Cuda { f, device, context })
    }

    fn enter(&self) -> Result<Inside<'_>> {
        check(&self.f, "CUDA", unsafe { (self.f.push)(self.context) })?;
        Ok(Inside(self))
    }

    /// Tell CUDA about the textures for the brightness (R8) and the colour (RG8). The OpenGL context must be current, here and
    /// in `take`.
    pub fn textures(&self, names: [u32; 2]) -> Result<Textures> {
        const TEXTURE_2D: c_uint = 0x0de1;
        const READ_ONLY: c_uint = 1;
        let _in = self.enter()?;
        let mut t = [std::ptr::null_mut(); 2];
        for i in 0..2 {
            let r = check(&self.f, "a texture for CUDA", unsafe { (self.f.gl_register)(&mut t[i], names[i], TEXTURE_2D, READ_ONLY) });
            if r.is_err() && i == 1 {
                unsafe { (self.f.unregister)(t[0]) };
            }
            r?;
        }
        Ok(Textures(t))
    }

    pub fn forget(&self, t: Textures) {
        if let Ok(_in) = self.enter() {
            t.0.iter().for_each(|t| unsafe { _ = (self.f.unregister)(*t) });
        }
    }

    /// Copy the textures into `out`, a picture of the encoder. The copy is complete afterwards.
    pub fn take(&self, t: &mut Textures, out: &Picture) -> Result<()> {
        let _in = self.enter()?;
        // CUDA waits here until OpenGL is ready with them.
        check(&self.f, "the textures", unsafe { (self.f.map)(2, t.0.as_mut_ptr(), std::ptr::null_mut()) })?;
        let r = (0..2).try_for_each(|i| {
            let mut array = std::ptr::null_mut();
            check(&self.f, "a texture", unsafe { (self.f.array)(&mut array, t.0[i], 0, 0) })?;
            self.copy(Side { kind: ARRAY, array, ..NOWHERE }, plane(out, i, true), out, i)
        });
        let r = r.and_then(|_| check(&self.f, "the copy", unsafe { (self.f.finish)() }));
        unsafe { (self.f.unmap)(2, t.0.as_mut_ptr(), std::ptr::null_mut()) };
        r
    }

    /// Copy a picture between the RAM and the card.
    pub fn move_picture(&self, from: &Picture, to: &Picture) -> Result<()> {
        let _in = self.enter()?;
        (0..2).try_for_each(|i| self.copy(plane(from, i, from.at == Place::Cuda), plane(to, i, to.at == Place::Cuda), to, i))?;
        check(&self.f, "the copy", unsafe { (self.f.finish)() })
    }

    fn copy(&self, from: Side, to: Side, size: &Picture, plane: usize) -> Result<()> {
        let c = Copy2 { from, to, width: size.w, height: if plane == 0 { size.h } else { size.h / 2 } };
        check(&self.f, "the copy", unsafe { (self.f.copy)(&c) })
    }
}

fn plane(p: &Picture, i: usize, card: bool) -> Side {
    let (at, pitch) = if i == 0 { (p.y, p.strides.0) } else { (p.uv, p.strides.1) };
    if card { Side { kind: DEVICE, device: at as u64, pitch, ..NOWHERE } } else { Side { kind: HOST, host: at as Pointer, pitch, ..NOWHERE } }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The places of the fields in `cuda.h`, for 64 bits.
    #[test]
    fn as_in_the_header() {
        use std::mem::{offset_of, size_of};
        let at = [offset_of!(Side, x), offset_of!(Side, y), offset_of!(Side, kind), offset_of!(Side, host), offset_of!(Side, device), offset_of!(Side, array), offset_of!(Side, pitch), size_of::<Side>()];
        assert_eq!(at, [0, 8, 16, 24, 32, 40, 48, 56]);
        assert_eq!([offset_of!(Copy2, to), offset_of!(Copy2, width), offset_of!(Copy2, height), size_of::<Copy2>()], [56, 112, 120, 128]);
    }
}
