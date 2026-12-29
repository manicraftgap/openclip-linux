//! A thin layer over libavcodec: owned objects, and errors with text. The encoders and the sound use it.
//!
//! The crate `ffmpeg-sys-next` makes the declarations from the headers of the FFmpeg that is there. So the program fits
//! to FFmpeg 6 and to FFmpeg 9 without changes here.

pub use ffmpeg_sys_next as ff;
use std::ffi::{CStr, CString};
use std::io::{Error, Result};
use std::ops::{Deref, DerefMut};

/// The version, for the log. For example "9.1".
pub fn version() -> String {
    unsafe { CStr::from_ptr(ff::av_version_info()) }.to_string_lossy().into_owned()
}

/// FFmpeg writes to stderr by itself: a line for each encoder that this PC does not have. Only the test mode wants it.
pub fn quiet() {
    unsafe { ff::av_log_set_level(if crate::STAMPS.load(std::sync::atomic::Ordering::Relaxed) { ff::AV_LOG_ERROR } else { ff::AV_LOG_QUIET }) };
}

/// A result below zero is an error.
pub fn check(what: &str, r: i32) -> Result<i32> {
    if r >= 0 {
        return Ok(r);
    }
    let mut text = [0 as std::ffi::c_char; 128];
    unsafe { ff::av_strerror(r, text.as_mut_ptr(), text.len()) };
    Err(Error::other(format!("{what}: {}", unsafe { CStr::from_ptr(text.as_ptr()) }.to_string_lossy())))
}

/// The graphics cards of this PC.
pub fn cards() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/dev/dri").into_iter().flatten().flatten().map(|e| e.path().to_string_lossy().into_owned()).collect();
    v.retain(|p| p.starts_with("/dev/dri/renderD"));
    v.sort();
    v
}

fn some<T>(p: *mut T) -> Result<*mut T> {
    if p.is_null() { Err(std::io::ErrorKind::OutOfMemory.into()) } else { Ok(p) }
}

/// An object of FFmpeg with its own function for the end.
macro_rules! owned {
    ($(#[$doc:meta])* $name:ident, $of:ty, $free:path) => {
        $(#[$doc])*
        pub struct $name(*mut $of);
        impl Drop for $name {
            fn drop(&mut self) {
                unsafe { $free(&mut self.0) }
            }
        }
        impl Deref for $name {
            type Target = $of;
            fn deref(&self) -> &$of {
                unsafe { &*self.0 }
            }
        }
        impl DerefMut for $name {
            fn deref_mut(&mut self) -> &mut $of {
                unsafe { &mut *self.0 }
            }
        }
    };
}

owned!(/** One picture, or one block of sound. */ Frame, ff::AVFrame, ff::av_frame_free);
owned!(/** One coded picture or block of sound. */ Packet, ff::AVPacket, ff::av_packet_free);
owned!(/** An encoder or decoder. */ Coder, ff::AVCodecContext, ff::avcodec_free_context);
owned!(/** A graphics card, or its pool of pictures. */ Buffer, ff::AVBufferRef, ff::av_buffer_unref);

impl Frame {
    pub fn new() -> Result<Frame> {
        Ok(Frame(some(unsafe { ff::av_frame_alloc() })?))
    }

    /// An NV12 picture in RAM.
    pub fn nv12(w: u32, h: u32) -> Result<Frame> {
        let mut f = Frame::new()?;
        (f.width, f.height) = (w as i32, h as i32);
        f.format = ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32;
        f.allocate()?;
        Ok(f)
    }

    /// Get the memory for the format and the size that the fields say.
    pub fn allocate(&mut self) -> Result<()> {
        check("memory for a frame", unsafe { ff::av_frame_get_buffer(self.0, 0) }).map(|_| ())
    }

    /// A picture in the memory of the graphics card.
    pub fn on_card(pool: &Buffer) -> Result<Frame> {
        let f = Frame::new()?;
        check("a picture on the graphics card", unsafe { ff::av_hwframe_get_buffer(pool.0, f.0, 0) })?;
        Ok(f)
    }

    /// Copy the picture `from` into this one. One of them is on the graphics card.
    pub fn copy(&mut self, from: &Frame) -> Result<()> {
        check("copy to the graphics card", unsafe { ff::av_hwframe_transfer_data(self.0, from.0, 0) }).map(|_| ())
    }

    /// This picture for `Place::Surface`.
    pub fn surface(&self) -> *mut std::ffi::c_void {
        self.0 as _
    }

    /// The time of this picture, and if it must be a keyframe.
    pub fn mark(&self, pts: i64, kind: ff::AVPictureType) {
        // Safe: the object belongs to one thread, and FFmpeg reads it only in `send`.
        unsafe { ((*self.0).pts, (*self.0).pict_type) = (pts, kind) };
    }

    /// The encoder can still read the sound of the call before. Then this gets new memory.
    pub fn writable(&mut self) -> Result<()> {
        check("a block of sound", unsafe { ff::av_frame_make_writable(self.0) }).map(|_| ())
    }
}

/// One plane of a surface, as a DMA-BUF.
#[derive(Clone, Copy, Debug)]
pub struct Plane {
    pub fd: i32,
    pub offset: u32,
    pub pitch: u32,
    pub modifier: u64,
    pub fourcc: u32,
}

/// The planes of a surface of VA-API, to write to them. They are valid as long as the frame lives that comes with them.
///
/// Safe when `surface` is the `AVFrame` of a surface that lives.
pub unsafe fn planes(surface: *mut std::ffi::c_void) -> Result<(Frame, Vec<Plane>)> {
    let mut f = Frame::new()?;
    f.format = ff::AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
    const WRITE_ALL_DIRECT: i32 = 2 | 4 | 8;
    check("the surface as a DMA-BUF", ff::av_hwframe_map(f.0, surface as *const ff::AVFrame, WRITE_ALL_DIRECT))?;
    let v = drm::read(&*(f.data[0] as *const drm::Frame));
    Ok((f, v))
}

/// Copy a picture between a surface and the RAM. Safe when both are frames that live.
pub unsafe fn transfer(to: *mut std::ffi::c_void, from: *mut std::ffi::c_void) -> Result<()> {
    check("copy between the graphics card and the RAM", ff::av_hwframe_transfer_data(to as _, from as _, 0)).map(|_| ())
}

/// `hwcontext_drm.h`, which the bindings do not have.
mod drm {
    use super::Plane;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Object {
        pub fd: i32,
        pub size: usize,
        pub modifier: u64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Part {
        pub object: i32,
        pub offset: isize,
        pub pitch: isize,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Layer {
        pub format: u32,
        pub count: i32,
        pub planes: [Part; 4],
    }
    #[repr(C)]
    pub struct Frame {
        pub objects: i32,
        pub object: [Object; 4],
        pub layers: i32,
        pub layer: [Layer; 4],
    }

    /// All planes in one list. Some drivers give NV12 as one layer with two planes, others as two layers.
    pub fn read(f: &Frame) -> Vec<Plane> {
        let mut v = vec![];
        for l in &f.layer[..f.layers.clamp(0, 4) as usize] {
            for (i, p) in l.planes[..l.count.clamp(0, 4) as usize].iter().enumerate() {
                let Some(o) = f.object.get(p.object as usize) else { continue };
                let fourcc = if l.format == u32::from_le_bytes(*b"NV12") { u32::from_le_bytes(if i == 0 { *b"R8  " } else { *b"GR88" }) } else { l.format };
                v.push(Plane { fd: o.fd, offset: p.offset as u32, pitch: p.pitch as u32, modifier: o.modifier, fourcc });
            }
        }
        v
    }

    #[cfg(test)]
    #[test]
    fn as_in_the_header() {
        use std::mem::{offset_of, size_of};
        assert_eq!([size_of::<Object>(), size_of::<Part>(), size_of::<Layer>(), size_of::<Frame>()], [24, 24, 104, 528]);
        assert_eq!([offset_of!(Frame, object), offset_of!(Frame, layers), offset_of!(Frame, layer), offset_of!(Layer, planes)], [8, 104, 112, 8]);
        let part = |offset| Part { object: 0, offset, pitch: 64 };
        let of = |f: &[u8; 4], count, planes| Layer { format: u32::from_le_bytes(*f), count, planes };
        let o = Object { fd: 5, size: 0, modifier: 9 };
        let (one, y, uv) = (of(b"NV12", 2, [part(0), part(640), part(0), part(0)]), of(b"R8  ", 1, [part(0); 4]), of(b"GR88", 1, [part(640); 4]));
        for f in [Frame { objects: 1, object: [o; 4], layers: 1, layer: [one; 4] }, Frame { objects: 1, object: [o; 4], layers: 2, layer: [y, uv, uv, uv] }] {
            assert_eq!(read(&f).iter().map(|p| (p.fd, p.offset, p.pitch, p.modifier, p.fourcc.to_le_bytes())).collect::<Vec<_>>(), [(5, 0, 64, 9, *b"R8  "), (5, 640, 64, 9, *b"GR88")]);
        }
    }
}

impl Packet {
    pub fn new() -> Result<Packet> {
        Ok(Packet(some(unsafe { ff::av_packet_alloc() })?))
    }
    pub fn bytes(&self) -> &[u8] {
        if self.data.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(self.data, self.size as usize) } }
    }
}

impl Buffer {
    /// Open a graphics card for VA-API. `node`: for example "/dev/dri/renderD128".
    pub fn card(node: &str) -> Result<Buffer> {
        let (mut b, node) = (std::ptr::null_mut(), CString::new(node)?);
        check("the graphics card", unsafe { ff::av_hwdevice_ctx_create(&mut b, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, node.as_ptr(), std::ptr::null_mut(), 0) })?;
        Ok(Buffer(b))
    }

    /// Open a card from NVIDIA. `id`: its number in CUDA.
    pub fn nvidia(id: i32) -> Result<Buffer> {
        let (mut b, id) = (std::ptr::null_mut(), CString::new(id.to_string())?);
        check("CUDA", unsafe { ff::av_hwdevice_ctx_create(&mut b, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, id.as_ptr(), std::ptr::null_mut(), 0) })?;
        Ok(Buffer(b))
    }

    /// The context that `nvidia` made: `cuda_ctx`, the first field of `AVCUDADeviceContext`.
    pub fn context(&self) -> *mut std::ffi::c_void {
        // Safe: this buffer holds an `AVHWDeviceContext`, and `hwctx` is what the kind of the card says.
        unsafe { *((*(self.data as *mut ff::AVHWDeviceContext)).hwctx as *const *mut std::ffi::c_void) }
    }

    /// A pool of NV12 pictures on the graphics card.
    pub fn pool(card: &Buffer, w: u32, h: u32, count: i32) -> Result<Buffer> {
        let nvidia = unsafe { (*(card.data as *mut ff::AVHWDeviceContext)).type_ } == ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA;
        let pool = Buffer(some(unsafe { ff::av_hwframe_ctx_alloc(card.0) })?);
        let c = unsafe { &mut *(pool.data as *mut ff::AVHWFramesContext) };
        c.format = if nvidia { ff::AVPixelFormat::AV_PIX_FMT_CUDA } else { ff::AVPixelFormat::AV_PIX_FMT_VAAPI };
        c.sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        (c.width, c.height, c.initial_pool_size) = (w as i32, h as i32, count);
        check("the pictures on the graphics card", unsafe { ff::av_hwframe_ctx_init(pool.0) })?;
        Ok(pool)
    }

    /// One more reference, for a field of FFmpeg that takes it.
    pub fn share(&self) -> *mut ff::AVBufferRef {
        unsafe { ff::av_buffer_ref(self.0) }
    }
}

impl Coder {
    /// The encoder with this name. Set the fields, then `open` it.
    pub fn encoder(name: &str) -> Result<Coder> {
        let c = CString::new(name)?;
        Coder::with(unsafe { ff::avcodec_find_encoder_by_name(c.as_ptr()) }, name)
    }

    pub fn decoder(id: ff::AVCodecID) -> Result<Coder> {
        Coder::with(unsafe { ff::avcodec_find_decoder(id) }, "decoder")
    }

    fn with(codec: *const ff::AVCodec, name: &str) -> Result<Coder> {
        if codec.is_null() {
            return Err(Error::other(format!("this FFmpeg has no {name}")));
        }
        Ok(Coder(some(unsafe { ff::avcodec_alloc_context3(codec) })?))
    }

    /// Open it with these options. Returns the names of the options that it does not know.
    pub fn open(&mut self, options: &[(&str, String)]) -> Result<Vec<String>> {
        let mut d = std::ptr::null_mut();
        for (k, v) in options {
            let (k, v) = (CString::new(*k)?, CString::new(v.as_str())?);
            unsafe { ff::av_dict_set(&mut d, k.as_ptr(), v.as_ptr(), 0) };
        }
        let r = unsafe { ff::avcodec_open2(self.0, self.codec, &mut d) };
        let mut left = vec![];
        let mut e = std::ptr::null();
        loop {
            e = unsafe { ff::av_dict_iterate(d, e) };
            if e.is_null() {
                break;
            }
            left.push(unsafe { CStr::from_ptr((*e).key) }.to_string_lossy().into_owned());
        }
        unsafe { ff::av_dict_free(&mut d) };
        check("open", r).map(|_| left)
    }

    /// Give a frame to an encoder. None = there are no more.
    pub fn send(&mut self, f: Option<&Frame>) -> Result<()> {
        check("the encoder", unsafe { ff::avcodec_send_frame(self.0, f.map_or(std::ptr::null(), |f| f.0)) }).map(|_| ())
    }

    /// Take a coded frame from an encoder. False = it has none now.
    pub fn receive(&mut self, p: &mut Packet) -> Result<bool> {
        ready("the encoder", unsafe { ff::avcodec_receive_packet(self.0, p.0) })
    }

    /// The header of the stream, for a decoder that needs one.
    pub fn set_header(&mut self, d: &[u8]) -> Result<()> {
        unsafe {
            // Zeros must follow: the decoder reads some bytes too many.
            let p = some(ff::av_mallocz(d.len() + 64) as *mut u8)?;
            std::ptr::copy_nonoverlapping(d.as_ptr(), p, d.len());
            (self.extradata, self.extradata_size) = (p, d.len() as i32);
        }
        Ok(())
    }

    /// Forget all frames, for a jump to another place.
    pub fn flush(&mut self) {
        unsafe { ff::avcodec_flush_buffers(self.0) };
    }

    pub fn send_packet(&mut self, p: Option<&Packet>) -> Result<()> {
        check("the decoder", unsafe { ff::avcodec_send_packet(self.0, p.map_or(std::ptr::null(), |p| p.0)) }).map(|_| ())
    }

    pub fn receive_frame(&mut self, f: &mut Frame) -> Result<bool> {
        ready("the decoder", unsafe { ff::avcodec_receive_frame(self.0, f.0) })
    }
}

impl Packet {
    /// A packet with a copy of these bytes.
    pub fn of(data: &[u8]) -> Result<Packet> {
        let p = Packet::new()?;
        check("a packet", unsafe { ff::av_new_packet(p.0, data.len() as i32) })?;
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), p.data, data.len()) };
        Ok(p)
    }
}

fn ready(what: &str, r: i32) -> Result<bool> {
    if r == ff::AVERROR(libc::EAGAIN) || r == ff::AVERROR_EOF {
        return Ok(false);
    }
    check(what, r).map(|_| true)
}
