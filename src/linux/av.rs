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
