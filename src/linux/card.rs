//! The picture of the screen to NV12, on the graphics card. The compositor gives its picture as a DMA-BUF: a number for memory
//! on the card. EGL makes a texture of it without a copy, and OpenGL writes NV12 with the same rules as nv12.rs. Then the
//! small picture goes to the encoder. When that one is on the same card, it goes there directly: to NVENC with cuda.rs, and for
//! AMD and Intel into the surface of VA-API, which is a DMA-BUF too. Else it goes through RAM.
//!
//! This is more than less work for the recorder. For a picture in RAM Hyprland stops everything until the card has given all
//! bytes, and with a busy card that takes many ms in each frame, also for the game. A DMA-BUF is only one more small job for
//! the card.
//!
//! There is no window and no screen here: EGL opens the card itself. Everything belongs to the thread of the recorder.

use crate::av;
use crate::cuda::{Cuda, Textures};
use crate::nv12::{Order, Picture, Place};
use crate::shape::fit;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::io::{Error, Result};
use std::rc::Rc;

type Pointer = *mut c_void;

#[link(name = "EGL")]
extern "C" {
    fn eglGetProcAddress(name: *const c_char) -> Pointer;
    fn eglGetError() -> c_int;
    fn eglInitialize(display: Pointer, major: *mut c_int, minor: *mut c_int) -> c_uint;
    fn eglTerminate(display: Pointer) -> c_uint;
    fn eglQueryString(display: Pointer, name: c_int) -> *const c_char;
    fn eglBindAPI(api: c_uint) -> c_uint;
    fn eglCreateContext(display: Pointer, config: Pointer, share: Pointer, attributes: *const c_int) -> Pointer;
    fn eglDestroyContext(display: Pointer, context: Pointer) -> c_uint;
    fn eglMakeCurrent(display: Pointer, draw: Pointer, read: Pointer, context: Pointer) -> c_uint;
}

macro_rules! functions {
    ($name:ident: $($f:ident ($($of:ty),*) $(-> $back:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct $name { $($f: unsafe extern "system" fn($($of),*) $(-> $back)?,)* }
        impl $name {
            fn load() -> Result<$name> {
                Ok($name { $($f: {
                    let name = concat!(stringify!($f), "\0");
                    // Safe: the types are the ones of the headers from Khronos.
                    unsafe {
                        let p = eglGetProcAddress(name.as_ptr() as *const c_char);
                        if p.is_null() {
                            return Err(Error::other(concat!("there is no ", stringify!($f))));
                        }
                        std::mem::transmute::<Pointer, unsafe extern "system" fn($($of),*) $(-> $back)?>(p)
                    }
                },)* })
            }
        }
    };
}

functions! { Egl:
    eglQueryDevicesEXT(c_int, *mut Pointer, *mut c_int) -> c_uint;
    eglQueryDeviceStringEXT(Pointer, c_int) -> *const c_char;
    eglGetPlatformDisplayEXT(c_uint, Pointer, *const c_int) -> Pointer;
    eglQueryDmaBufFormatsEXT(Pointer, c_int, *mut c_int, *mut c_int) -> c_uint;
    eglQueryDmaBufModifiersEXT(Pointer, c_int, c_int, *mut u64, *mut c_uint, *mut c_int) -> c_uint;
    eglCreateImageKHR(Pointer, Pointer, c_uint, Pointer, *const c_int) -> Pointer;
    eglDestroyImageKHR(Pointer, Pointer) -> c_uint;
}

functions! { Gl:
    glGetError() -> c_uint;
    glGetString(c_uint) -> *const c_char;
    glGenTextures(c_int, *mut c_uint);
    glDeleteTextures(c_int, *const c_uint);
    glBindTexture(c_uint, c_uint);
    glTexParameteri(c_uint, c_uint, c_int);
    glTexImage2D(c_uint, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint, *const c_void);
    glEGLImageTargetTexture2DOES(c_uint, Pointer);
    glGenFramebuffers(c_int, *mut c_uint);
    glDeleteFramebuffers(c_int, *const c_uint);
    glBindFramebuffer(c_uint, c_uint);
    glFramebufferTexture2D(c_uint, c_uint, c_uint, c_uint, c_int);
    glCheckFramebufferStatus(c_uint) -> c_uint;
    glViewport(c_int, c_int, c_int, c_int);
    glClearColor(f32, f32, f32, f32);
    glClear(c_uint);
    glCreateShader(c_uint) -> c_uint;
    glShaderSource(c_uint, c_int, *const *const c_char, *const c_int);
    glCompileShader(c_uint);
    glGetShaderiv(c_uint, c_uint, *mut c_int);
    glGetShaderInfoLog(c_uint, c_int, *mut c_int, *mut c_char);
    glCreateProgram() -> c_uint;
    glAttachShader(c_uint, c_uint);
    glLinkProgram(c_uint);
    glGetProgramiv(c_uint, c_uint, *mut c_int);
    glUseProgram(c_uint);
    glGetUniformLocation(c_uint, *const c_char) -> c_int;
    glUniform4i(c_int, c_int, c_int, c_int, c_int);
    glUniform1i(c_int, c_int);
    glGenVertexArrays(c_int, *mut c_uint);
    glBindVertexArray(c_uint);
    glDrawArrays(c_uint, c_int, c_int);
    glGenBuffers(c_int, *mut c_uint);
    glBindBuffer(c_uint, c_uint);
    glBufferData(c_uint, isize, *const c_void, c_uint);
    glMapBufferRange(c_uint, isize, isize, c_uint) -> *const u8;
    glUnmapBuffer(c_uint) -> u8;
    glPixelStorei(c_uint, c_int);
    glReadPixels(c_int, c_int, c_int, c_int, c_uint, c_uint, *mut c_void);
    glFlush();
    glFinish();
    glBlitFramebuffer(c_int, c_int, c_int, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint);
    glDisable(c_uint);
}

const NONE: c_int = 0x3038;
const TEXTURE_2D: c_uint = 0x0de1;
const FRAMEBUFFER: c_uint = 0x8d40;
const PIXEL_PACK_BUFFER: c_uint = 0x88eb;
const UNSIGNED_BYTE: c_uint = 0x1401;
const RED: c_uint = 0x1903;
const RG: c_uint = 0x8227;
const RGBA: c_uint = 0x1908;
/// The formats of the textures: 8 bits for one colour, for two, and for four.
const R8: c_int = 0x8229;
const RG8: c_int = 0x822b;
const RGBA8: c_int = 0x8058;

/// The four letters of a format, as `drm_fourcc.h` makes a number of them.
const fn four(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

/// The formats in which we take a DMA-BUF. The first ones are what the usual screen has.
pub const FORMATS: [u32; 8] = [four(b"XR24"), four(b"AR24"), four(b"XB24"), four(b"AB24"), four(b"XR30"), four(b"AR30"), four(b"XB30"), four(b"AB30")];

/// The pixels lie in lines, one after the other. Each card can read it, and none likes it.
const LINEAR: u64 = 0;
/// "Ask the driver." We do not.
const UNKNOWN: u64 = 0x00ff_ffff_ffff_ffff;

/// A picture in the memory of a graphics card.
#[derive(Clone, Debug)]
pub struct Shared {
    /// For each plane: the number of the memory, where it begins there, and the bytes from one line to the next.
    pub planes: Vec<(i32, u32, u32)>,
    pub fourcc: u32,
    /// How the pixels lie in the memory.
    pub modifier: u64,
    /// The size of the whole picture.
    pub size: (usize, usize),
    /// The part that we want: left, top, width and height.
    pub part: (usize, usize, usize, usize),
    /// As in `nv12::Image`.
    pub turn: u32,
}

/// The way from the card of the screen to the encoder on the same card, without RAM.
#[derive(Clone)]
pub enum Device {
    /// To NVENC.
    Cuda(Rc<Cuda>),
    /// To the surfaces of VA-API on this card, as "/dev/dri/renderD128".
    Render(String),
}

impl Device {
    /// Bring a picture from RAM to its place on the card.
    pub fn upload(&self, from: &Picture, to: &Picture) -> Result<()> {
        match (self, to.at) {
            (Device::Cuda(c), _) => c.move_picture(from, to),
            (_, Place::Surface(s)) => {
                let f = av::Frame::nv12(to.w as u32, to.h as u32)?;
                // Safe: both are frames that live, and all have the same size.
                unsafe {
                    for y in 0..to.h * 3 / 2 {
                        let (p, at, y) = if y < to.h { (0, from.y.add(y * from.strides.0), y) } else { (1, from.uv.add((y - to.h) * from.strides.1), y - to.h) };
                        std::ptr::copy_nonoverlapping(at, f.data[p].add(y * f.linesize[p] as usize), to.w);
                    }
                    av::transfer(s, f.surface())
                }
            }
            _ => Err(Error::other("no way to the encoder")),
        }
    }
}

/// The graphics cards that EGL knows, and what each of them can read.
pub struct Cards {
    egl: Rc<Egl>,
    list: Vec<Found>,
}

struct Found {
    display: Display,
    /// Its name for VA-API, as "/dev/dri/renderD128".
    node: Option<String>,
    /// For each of `FORMATS` that it knows: how the pixels may lie.
    reads: Vec<(u32, Vec<u64>)>,
}

/// The connection of EGL to one card. The end of it is the end of everything there.
struct Display(Pointer);

impl Drop for Display {
    fn drop(&mut self) {
        unsafe { eglTerminate(self.0) };
    }
}

fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

fn problem(what: &str) -> Error {
    Error::other(format!("{what} (EGL {:#x})", unsafe { eglGetError() }))
}

impl Cards {
    /// Look for the cards. `soft`: also take the one that is only a program. For the tests.
    pub fn find(soft: bool) -> Result<Cards> {
        const PLATFORM_DEVICE: c_uint = 0x313f;
        const EXTENSIONS: c_int = 0x3055;
        let egl = Egl::load()?;
        let (mut all, mut n) = ([std::ptr::null_mut(); 16], 0);
        if unsafe { (egl.eglQueryDevicesEXT)(16, all.as_mut_ptr(), &mut n) } == 0 {
            return Err(problem("EGL does not say which cards there are"));
        }
        let mut list = vec![];
        for d in &all[..n as usize] {
            let what = text(unsafe { (egl.eglQueryDeviceStringEXT)(*d, EXTENSIONS) });
            if what.contains("software") && !soft {
                continue;
            }
            let p = unsafe { (egl.eglGetPlatformDisplayEXT)(PLATFORM_DEVICE, *d, std::ptr::null()) };
            if p.is_null() || unsafe { eglInitialize(p, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
                continue;
            }
            let display = Display(p);
            let can = text(unsafe { eglQueryString(p, EXTENSIONS) });
            let must = ["EGL_EXT_image_dma_buf_import_modifiers", "EGL_KHR_surfaceless_context", "EGL_KHR_no_config_context"];
            if must.iter().all(|m| can.split(' ').any(|c| c == *m)) {
                let reads = reads(&egl, p);
                const RENDER_NODE: c_int = 0x3377;
                let node = what.contains("EGL_EXT_device_drm_render_node").then(|| text(unsafe { (egl.eglQueryDeviceStringEXT)(*d, RENDER_NODE) })).filter(|n| !n.is_empty());
                list.push(Found { display, node, reads });
            }
        }
        Ok(Cards { egl: Rc::new(egl), list })
    }

    /// What we can take from the compositor: formats, and how the pixels may lie in them.
    pub fn offers(&self) -> Vec<(Vec<u32>, Vec<u64>)> {
        let mut v: Vec<(Vec<u32>, Vec<u64>)> = vec![];
        for f in FORMATS {
            let mut m: Vec<u64> = vec![];
            for r in self.list.iter().flat_map(|c| &c.reads).filter(|r| r.0 == f) {
                m.extend(r.1.iter().filter(|x| !m.contains(x)).copied().collect::<Vec<_>>());
            }
            match v.iter_mut().find(|x| x.1 == m) {
                _ if m.is_empty() => {}
                Some(x) => x.0.push(f),
                None => v.push((vec![f], m)),
            }
        }
        v
    }

    /// Open the card that can read this picture. The way of the pixels in the memory says which one: each maker has its own.
    pub fn open(mut self, img: &Shared) -> Result<Card> {
        let i = self.list.iter().position(|c| c.reads.iter().any(|r| r.0 == img.fourcc && r.1.contains(&img.modifier)));
        let i = i.ok_or_else(|| Error::other(format!("no card reads the form {:#x}", img.modifier)))?;
        let found = self.list.swap_remove(i);
        let mut c = Card::new(self.egl.clone(), found.display)?;
        c.node = found.node;
        Ok(c)
    }
}

/// Which of our formats this card can use as a normal texture.
fn reads(egl: &Egl, display: Pointer) -> Vec<(u32, Vec<u64>)> {
    let (mut all, mut n) = ([0; 512], 0);
    if unsafe { (egl.eglQueryDmaBufFormatsEXT)(display, 512, all.as_mut_ptr(), &mut n) } == 0 {
        return vec![];
    }
    let all = &all[..n.clamp(0, 512) as usize];
    let one = |f: u32| {
        let (mut m, mut special, mut n) = ([0u64; 256], [0u32; 256], 0);
        let ok = unsafe { (egl.eglQueryDmaBufModifiersEXT)(display, f as c_int, 256, m.as_mut_ptr(), special.as_mut_ptr(), &mut n) } != 0;
        let n = if ok { n.clamp(0, 256) as usize } else { 0 };
        let mut v: Vec<u64> = (0..n).filter(|i| special[*i] == 0 && m[*i] != UNKNOWN).map(|i| m[i]).collect();
        // With two cards nobody can say from which one lines come, and the wrong one may show nothing.
        if v.iter().any(|m| *m != LINEAR) {
            v.retain(|m| *m != LINEAR);
        }
        (f, v)
    };
    FORMATS.iter().filter(|f| all.contains(&(**f as c_int))).map(|f| one(*f)).filter(|r| !r.1.is_empty()).collect()
}

/// Everything about the place of the pixels. `part`: the wanted part of the texture. `size`: the upright picture.
/// `place`: where it lies in the clip.
const HEAD: &str = "#version 330 core
uniform sampler2D screen;
uniform ivec4 part, size, place;
uniform int turn;
out vec4 result;

// Pixel p of the upright picture.
vec3 texel(ivec2 p) {
    p = clamp(p, ivec2(0), size.xy - 1);
    int x = (turn & 4) != 0 ? size.x - 1 - p.x : p.x;
    ivec2 at = ivec2(x, p.y);
    if ((turn & 3) == 1) at = ivec2(p.y, size.x - 1 - x);
    if ((turn & 3) == 2) at = ivec2(size.x - 1 - x, size.y - 1 - p.y);
    if ((turn & 3) == 3) at = ivec2(size.y - 1 - p.y, x);
    return texelFetch(screen, part.xy + at, 0).rgb;
}
";

/// The upright picture in another size: the mean of the covered area, or for a larger one the two nearest pixels.
const SCALE: &str = "
// The first pixel, and the place in units of pixels: from a to b for a smaller picture, the middle in a for a larger one.
void side(int i, int from, int to, out int first, out int n, out float a, out float b) {
    float s = float(from) / float(to);
    if (from >= to) {
        a = float(i) * s;
        b = min(float(i + 1) * s, float(from));
        first = int(a + 1e-3);
        n = max(int(ceil(b - 1e-3)) - first, 1);
    } else {
        a = clamp((float(i) + 0.5) * s - 0.5, 0.0, float(from - 1));
        b = -1.0;
        first = int(a);
        n = 2;
    }
}
float part_of(int x, int first, float a, float b) {
    if (b < 0.0) return x == first ? 1.0 - fract(a) : fract(a);
    return max(min(float(x + 1), b) - max(float(x), a), 0.0) / (b - a);
}
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy), first, n;
    vec2 a, b;
    side(p.x, size.x, place.z, first.x, n.x, a.x, b.x);
    side(p.y, size.y, place.w, first.y, n.y, a.y, b.y);
    vec3 sum = vec3(0.0);
    for (int y = first.y; y < first.y + n.y; y++) {
        vec3 line = vec3(0.0);
        for (int x = first.x; x < first.x + n.x; x++) line += texel(ivec2(x, y)) * part_of(x, first.x, a.x, b.x);
        sum += line * part_of(y, first.y, a.y, b.y);
    }
    result = vec4(sum, 1.0);
}
";

/// BT.709 with the limited range, as in nv12.rs.
const BRIGHT: &str = "
void main() {
    vec3 c = texel(ivec2(gl_FragCoord.xy) - place.xy);
    result = vec4((16.0 + 219.0 * dot(c, vec3(0.2126, 0.7152, 0.0722))) / 255.0);
}
";
const COLOUR: &str = "
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy) * 2 - place.xy;
    vec3 c = (texel(p) + texel(p + ivec2(1, 0)) + texel(p + ivec2(0, 1)) + texel(p + ivec2(1, 1))) / 4.0;
    float y = dot(c, vec3(0.2126, 0.7152, 0.0722));
    result = vec4((128.0 + 224.0 * vec2(c.b - y, c.r - y) / vec2(1.8556, 1.5748)) / 255.0, 0.0, 1.0);
}
";

/// One triangle that covers everything.
const CORNERS: &str = "#version 330 core
void main() { gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0); }
";

struct Program {
    id: c_uint,
    part: c_int,
    size: c_int,
    place: c_int,
    turn: c_int,
}

/// A texture to write to.
#[derive(Clone, Copy, Default)]
struct Sheet {
    texture: c_uint,
    frame: c_uint,
    size: (usize, usize),
}

/// One card that is ready to work. It is the current one of this thread as long as it lives.
pub struct Card {
    egl: Rc<Egl>,
    gl: Gl,
    display: Display,
    context: Pointer,
    /// To make another size, for the brightness, and for the colour.
    programs: Vec<Program>,
    /// The texture of the screen.
    screen: c_uint,
    /// To read from it.
    look: c_uint,
    /// The picture in the size of the clip. The next ones are the brightness and the colour.
    small: Sheet,
    out: [Sheet; 2],
    /// Memory for the way to the RAM.
    pack: c_uint,
    /// When it is a card from NVIDIA: the way to the encoder, and the textures of `out` there.
    pub cuda: Option<Rc<Cuda>>,
    linked: Option<Textures>,
    /// Why `cuda` is not there.
    pub no_cuda: String,
    /// Its name for VA-API.
    pub node: Option<String>,
    pub name: String,
}

impl Card {
    fn new(egl: Rc<Egl>, display: Display) -> Result<Card> {
        const OPENGL_API: c_uint = 0x30a2;
        const OPENGL_330: [c_int; 6] = [0x3098, 3, 0x30fb, 3, 0x30fd, 1];
        // Our jobs are small. They must not wait for the large ones of the game.
        const FIRST: [c_int; 2] = [0x3100, 0x3101];
        let null = std::ptr::null_mut();
        let context = unsafe {
            if eglBindAPI(OPENGL_API) == 0 {
                return Err(problem("this card has no OpenGL"));
            }
            let make = |first: &[c_int]| eglCreateContext(display.0, null, null, [&OPENGL_330[..], first, &[NONE]].concat().as_ptr());
            let c = make(&FIRST);
            if c.is_null() { make(&[]) } else { c }
        };
        if context.is_null() {
            return Err(problem("this card has no OpenGL 3.3"));
        }
        if unsafe { eglMakeCurrent(display.0, null, null, context) } == 0 {
            let e = problem("OpenGL does not start");
            unsafe { eglDestroyContext(display.0, context) };
            return Err(e);
        }
        let gl = Gl::load()?;
        const RENDERER: c_uint = 0x1f01;
        let name = text(unsafe { (gl.glGetString)(RENDERER) });
        let mut c = Card {
            egl, gl, display, context, programs: vec![], screen: 0, look: 0, small: Sheet::default(), out: Default::default(), pack: 0, cuda: None, linked: None,
            no_cuda: String::new(), node: None, name: name.split('/').next().unwrap_or_default().trim().into(),
        };
        unsafe {
            let mut lines = 0;
            (c.gl.glGenVertexArrays)(1, &mut lines);
            (c.gl.glBindVertexArray)(lines);
            (c.gl.glGenBuffers)(1, &mut c.pack);
            (c.gl.glGenFramebuffers)(1, &mut c.look);
            // No noise in the last bit.
            (c.gl.glDisable)(0x0bd0);
        }
        for s in [SCALE, BRIGHT, COLOUR] {
            let p = c.program(s)?;
            c.programs.push(p);
        }
        match Cuda::new() {
            Ok(x) => c.cuda = Some(Rc::new(x)),
            Err(e) => c.no_cuda = e.to_string(),
        }
        Ok(c)
    }

    fn program(&self, body: &str) -> Result<Program> {
        const VERTEX: c_uint = 0x8b31;
        const FRAGMENT: c_uint = 0x8b30;
        let gl = &self.gl;
        unsafe {
            let id = (gl.glCreateProgram)();
            for (kind, source) in [(VERTEX, CORNERS.to_string()), (FRAGMENT, format!("{HEAD}{body}"))] {
                let (s, source, mut ok) = ((gl.glCreateShader)(kind), CString::new(source)?, 0);
                (gl.glShaderSource)(s, 1, &source.as_ptr(), std::ptr::null());
                (gl.glCompileShader)(s);
                (gl.glGetShaderiv)(s, 0x8b81, &mut ok);
                if ok == 0 {
                    let mut why = [0 as c_char; 400];
                    (gl.glGetShaderInfoLog)(s, 400, std::ptr::null_mut(), why.as_mut_ptr());
                    return Err(Error::other(format!("a program for the card: {}", text(why.as_ptr()).trim())));
                }
                (gl.glAttachShader)(id, s);
            }
            let mut ok = 0;
            (gl.glLinkProgram)(id);
            (gl.glGetProgramiv)(id, 0x8b82, &mut ok);
            if ok == 0 {
                return Err(Error::other("a program for the card does not link"));
            }
            let at = |n: &CStr| (gl.glGetUniformLocation)(id, n.as_ptr());
            Ok(Program { id, part: at(c"part"), size: at(c"size"), place: at(c"place"), turn: at(c"turn") })
        }
    }

    fn ok(&self, what: &str) -> Result<()> {
        match unsafe { (self.gl.glGetError)() } {
            0 => Ok(()),
            e => Err(Error::other(format!("{what} (OpenGL {e:#x})"))),
        }
    }

    /// A new texture, bound. Without the two settings it would not be complete.
    fn texture(&self) -> c_uint {
        let mut t = 0;
        unsafe {
            (self.gl.glGenTextures)(1, &mut t);
            (self.gl.glBindTexture)(TEXTURE_2D, t);
            const NEAREST: c_int = 0x2600;
            [0x2800, 0x2801].iter().for_each(|k| (self.gl.glTexParameteri)(TEXTURE_2D, *k, NEAREST));
        }
        t
    }

    fn sheet(&self, size: (usize, usize), format: c_int) -> Result<Sheet> {
        let gl = &self.gl;
        let mut s = Sheet { texture: self.texture(), frame: 0, size };
        unsafe {
            (gl.glTexImage2D)(TEXTURE_2D, 0, format, size.0 as c_int, size.1 as c_int, 0, RGBA, UNSIGNED_BYTE, std::ptr::null());
            (gl.glGenFramebuffers)(1, &mut s.frame);
        }
        self.aim(s.frame, s.texture)?;
        self.ok("a texture")?;
        Ok(s)
    }

    /// Read from this texture, or write to it.
    fn aim(&self, frame: c_uint, texture: c_uint) -> Result<()> {
        const COMPLETE: c_uint = 0x8cd5;
        unsafe {
            (self.gl.glBindFramebuffer)(FRAMEBUFFER, frame);
            (self.gl.glFramebufferTexture2D)(FRAMEBUFFER, 0x8ce0, TEXTURE_2D, texture, 0);
            match (self.gl.glCheckFramebufferStatus)(FRAMEBUFFER) {
                COMPLETE => Ok(()),
                e => Err(Error::other(format!("a texture is not complete ({e:#x})"))),
            }
        }
    }

    fn forget(&self, s: Sheet) {
        unsafe {
            (self.gl.glDeleteFramebuffers)(1, &s.frame);
            (self.gl.glDeleteTextures)(1, &s.texture);
        }
    }

    /// Make the texture `screen` of the picture.
    fn import(&mut self, img: &Shared) -> Result<()> {
        let new = self.shared(img.size, img.fourcc, img.modifier, &img.planes, "the picture of the compositor")?;
        if self.screen != 0 {
            unsafe { (self.gl.glDeleteTextures)(1, &self.screen) };
        }
        self.screen = new;
        Ok(())
    }

    /// Make a texture of a DMA-BUF. There is no copy: it is the same memory.
    fn shared(&self, size: (usize, usize), fourcc: u32, modifier: u64, planes: &[(i32, u32, u32)], what: &str) -> Result<c_uint> {
        const LINUX_DMA_BUF: c_uint = 0x3270;
        // For each plane: the memory, the begin, the bytes of a line, and the two halves of the modifier.
        const PLANES: [[c_int; 5]; 4] = [
            [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
            [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
            [0x3278, 0x3279, 0x327a, 0x3447, 0x3448],
            [0x3440, 0x3441, 0x3442, 0x3449, 0x344a],
        ];
        let mut a = vec![0x3057, size.0 as c_int, 0x3056, size.1 as c_int, 0x3271, fourcc as c_int];
        for (p, k) in planes.iter().zip(PLANES) {
            a.extend([k[0], p.0, k[1], p.1 as c_int, k[2], p.2 as c_int, k[3], modifier as u32 as c_int, k[4], (modifier >> 32) as c_int]);
        }
        a.push(NONE);
        let (egl, gl, null) = (&self.egl, &self.gl, std::ptr::null_mut());
        let image = unsafe { (egl.eglCreateImageKHR)(self.display.0, null, LINUX_DMA_BUF, null, a.as_ptr()) };
        if image.is_null() {
            return Err(problem(&format!("the card does not take {what}")));
        }
        let t = self.texture();
        unsafe {
            (gl.glEGLImageTargetTexture2DOES)(TEXTURE_2D, image);
            // The texture keeps the memory.
            (egl.eglDestroyImageKHR)(self.display.0, image);
        }
        let r = self.ok(&format!("{what} is no texture"));
        if r.is_err() {
            unsafe { (gl.glDeleteTextures)(1, &t) };
        }
        r.map(|_| t)
    }

    /// Run a program for all pixels of `to` that lie in `at`.
    #[allow(clippy::too_many_arguments)]
    fn draw(&self, program: usize, from: c_uint, to: &Sheet, at: [usize; 4], part: (usize, usize), size: (usize, usize), place: [usize; 4], turn: u32) {
        let (gl, p) = (&self.gl, &self.programs[program]);
        let four = |at: c_int, v: [usize; 4]| unsafe { (gl.glUniform4i)(at, v[0] as c_int, v[1] as c_int, v[2] as c_int, v[3] as c_int) };
        unsafe {
            (gl.glBindFramebuffer)(FRAMEBUFFER, to.frame);
            (gl.glBindTexture)(TEXTURE_2D, from);
            (gl.glUseProgram)(p.id);
            four(p.part, [part.0, part.1, 0, 0]);
            four(p.size, [size.0, size.1, 0, 0]);
            four(p.place, place);
            (gl.glUniform1i)(p.turn, turn as c_int);
            (gl.glViewport)(at[0] as c_int, at[1] as c_int, at[2] as c_int, at[3] as c_int);
            (gl.glDrawArrays)(4, 0, 3);
        }
    }

    /// Write `img` into `out`. A picture with another shape gets black bars.
    pub fn convert(&mut self, img: &Shared, out: &Picture) -> Result<()> {
        self.import(img)?;
        self.nv12(img.part, img.turn, (out.w, out.h))?;
        self.give(out)
    }

    /// The part of the texture `screen` to NV12 with this size, on the card.
    fn nv12(&mut self, part: (usize, usize, usize, usize), turn: u32, to: (usize, usize)) -> Result<()> {
        if self.out[0].size != to {
            self.end_of_link();
            self.out.iter().for_each(|s| self.forget(*s));
            self.out = Default::default();
            self.out = [self.sheet(to, R8)?, self.sheet((to.0 / 2, to.1 / 2), RG8)?];
        }
        let size = if turn % 2 == 1 { (part.3, part.2) } else { (part.2, part.3) };
        let p = fit((size.0 as u32, size.1 as u32), (to.0 as u32, to.1 as u32));
        let [x, y, w, h] = [p.0, p.1, p.2, p.3].map(|v| v as usize);
        if (w, h) != to {
            for (s, v) in self.out.iter().zip([16.0 / 255.0, 128.0 / 255.0]) {
                unsafe {
                    (self.gl.glBindFramebuffer)(FRAMEBUFFER, s.frame);
                    (self.gl.glClearColor)(v, v, v, v);
                    (self.gl.glClear)(0x4000);
                }
            }
        }
        // As in nv12.rs: one line or column too many is no reason to scale.
        let same = size.0 - size.0.min(w) <= 1 && size.1 - size.1.min(h) <= 1 && w <= size.0 && h <= size.1;
        let (mut from, mut start, mut size, mut turn) = (self.screen, (part.0, part.1), size, turn);
        if !same {
            if self.small.size != (w, h) {
                self.forget(self.small);
                self.small = Sheet::default();
                self.small = self.sheet((w, h), RGBA8)?;
            }
            self.draw(0, from, &self.small, [0, 0, w, h], start, size, [0, 0, w, h], turn);
            (from, start, size, turn) = (self.small.texture, (0, 0), (w, h), 0);
        }
        self.draw(1, from, &self.out[0], [x, y, w, h], start, size, [x, y, w, h], turn);
        self.draw(2, from, &self.out[1], [x / 2, y / 2, w / 2, h / 2], start, size, [x, y, w, h], turn);
        self.ok("the card did not make the picture")
    }

    /// Bring the NV12 picture to its place: on the card, or in RAM.
    fn give(&mut self, out: &Picture) -> Result<()> {
        match out.at {
            Place::Ram => return self.read(&self.out, [(RED, out.y, out.strides.0), (RG, out.uv, out.strides.1)]),
            Place::Surface(s) => {
                // Safe: it is a frame of the encoder.
                let (_open, planes) = unsafe { av::planes(s)? };
                return self.fill(&planes);
            }
            Place::Cuda => {}
        }
        let cuda = self.cuda.clone().ok_or_else(|| Error::other("no way to the encoder"))?;
        if self.linked.is_none() {
            self.linked = Some(cuda.textures([self.out[0].texture, self.out[1].texture])?);
        }
        cuda.take(self.linked.as_mut().unwrap(), out)
    }

    /// Copy the two parts into the planes of a surface.
    fn fill(&self, planes: &[av::Plane]) -> Result<()> {
        const READ: c_uint = 0x8ca8;
        const COLOURS: c_uint = 0x4000;
        const NEAREST: c_uint = 0x2600;
        if planes.len() != 2 {
            return Err(Error::other(format!("the surface has {} planes, not 2", planes.len())));
        }
        for (s, p) in self.out.iter().zip(planes) {
            let t = self.shared(s.size, p.fourcc, p.modifier, &[(p.fd, p.offset, p.pitch)], "the surface of the encoder")?;
            let (w, h) = (s.size.0 as c_int, s.size.1 as c_int);
            let r = self.aim(self.look, t);
            unsafe {
                if r.is_ok() {
                    (self.gl.glBindFramebuffer)(READ, s.frame);
                    (self.gl.glBlitFramebuffer)(0, 0, w, h, 0, 0, w, h, COLOURS, NEAREST);
                }
                (self.gl.glDeleteTextures)(1, &t);
            }
            r?;
        }
        // The encoder does not wait for OpenGL on each driver.
        unsafe { (self.gl.glFinish)() };
        self.ok("the way to the surface of the encoder")
    }

    /// Copy the two parts to RAM. Each has a format, a place, and the bytes from one line to the next there.
    fn read(&self, from: &[Sheet; 2], to: [(c_uint, *mut u8, usize); 2]) -> Result<()> {
        let gl = &self.gl;
        let all: usize = from.iter().map(|s| s.size.0 * s.size.1).zip([1, 2]).map(|(n, k)| n * k).sum();
        let mut at = 0;
        unsafe {
            (gl.glBindBuffer)(PIXEL_PACK_BUFFER, self.pack);
            // New memory each time: the driver knows then that nobody needs the old one.
            (gl.glBufferData)(PIXEL_PACK_BUFFER, all as isize, std::ptr::null(), 0x88e1);
            (gl.glPixelStorei)(0x0d05, 1);
            for (s, t) in from.iter().zip(to) {
                (gl.glBindFramebuffer)(FRAMEBUFFER, s.frame);
                (gl.glReadPixels)(0, 0, s.size.0 as c_int, s.size.1 as c_int, t.0, UNSIGNED_BYTE, at as *mut c_void);
                at += s.size.0 * s.size.1 * if t.0 == RED { 1 } else { 2 };
            }
            (gl.glFlush)();
            // This waits for the card.
            let mut p = (gl.glMapBufferRange)(PIXEL_PACK_BUFFER, 0, all as isize, 1);
            let good = !p.is_null();
            if good {
                for (s, t) in from.iter().zip(to) {
                    let line = s.size.0 * if t.0 == RED { 1 } else { 2 };
                    (0..s.size.1).for_each(|y| std::ptr::copy_nonoverlapping(p.add(y * line), t.1.add(y * t.2), line));
                    p = p.add(line * s.size.1);
                }
                (gl.glUnmapBuffer)(PIXEL_PACK_BUFFER);
            }
            (gl.glBindBuffer)(PIXEL_PACK_BUFFER, 0);
            if !good {
                return Err(Error::other("the card does not give the picture to the RAM"));
            }
        }
        self.ok("the way to the RAM")
    }

    /// Does the way to the encoder give the same picture as the way to the RAM? It must follow `convert` with this `out`.
    pub fn same_there(&self, out: &Picture) -> Result<()> {
        let n = out.w * out.h;
        let mut two = [vec![0u8; n * 3 / 2], vec![0u8; n * 3 / 2]];
        let ram = |v: &mut Vec<u8>| Picture { y: v.as_mut_ptr(), uv: unsafe { v.as_mut_ptr().add(n) }, strides: (out.w, out.w), w: out.w, h: out.h, at: Place::Ram };
        match (out.at, &self.cuda) {
            (Place::Cuda, Some(cuda)) => cuda.move_picture(out, &ram(&mut two[0]))?,
            (Place::Surface(s), _) => {
                let f = av::Frame::nv12(out.w as u32, out.h as u32)?;
                // Safe: both are frames that live, and the copy has this size.
                unsafe {
                    av::transfer(f.surface(), s)?;
                    for y in 0..out.h * 3 / 2 {
                        let (p, from) = if y < out.h { (0, y) } else { (1, y - out.h) };
                        std::ptr::copy_nonoverlapping(f.data[p].add(from * f.linesize[p] as usize), two[0].as_mut_ptr().add(y * out.w), out.w);
                    }
                }
            }
            _ => return Ok(()),
        }
        let p = ram(&mut two[1]);
        self.read(&self.out, [(RED, p.y, out.w), (RG, p.uv, out.w)])?;
        if two[0] == two[1] { Ok(()) } else { Err(Error::other("the copy for the encoder is not the same picture")) }
    }

    /// A copy of the picture in RAM: as `nv12::Converter::keep`, but not upright.
    pub fn keep(&mut self, img: &Shared) -> Result<(Vec<u8>, usize, usize, Order)> {
        self.import(img)?;
        self.aim(self.look, self.screen)?;
        let (x, y, w, h) = img.part;
        let mut v = vec![0u8; w * h * 4];
        unsafe { (self.gl.glReadPixels)(x as c_int, y as c_int, w as c_int, h as c_int, RGBA, UNSIGNED_BYTE, v.as_mut_ptr() as Pointer) };
        self.ok("the last picture")?;
        Ok((v, w, h, Order::Rgbx))
    }

    fn end_of_link(&mut self) {
        if let (Some(t), Some(c)) = (self.linked.take(), &self.cuda) {
            c.forget(t);
        }
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        self.end_of_link();
        self.cuda = None;
        let null = std::ptr::null_mut();
        // The textures and programs end with the context.
        unsafe {
            eglMakeCurrent(self.display.0, null, null, null);
            eglDestroyContext(self.display.0, self.context);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nv12::{Converter, Image};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// The programs run on Mesa's card that is only a program, and it takes normal memory for a DMA-BUF.
    fn soft() -> Option<Cards> {
        let c = Cards::find(true).ok().filter(|c| c.offers().iter().any(|o| o.1.contains(&LINEAR)));
        if c.is_none() {
            println!("no OpenGL here, so there is no test");
        }
        c
    }

    /// EGL has one connection to a card for the whole program, and the end of `Cards` ends it. So one test at a time.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn memory(data: &[u8]) -> OwnedFd {
        unsafe {
            let fd = libc::memfd_create(c"picture".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
            assert!(fd >= 0 && libc::write(fd, data.as_ptr() as *const c_void, data.len()) == data.len() as isize);
            OwnedFd::from_raw_fd(fd)
        }
    }

    /// Something like a desktop: areas, thin lines, slopes of colour and noise.
    fn desk(w: usize, h: usize, ten: bool) -> Vec<u8> {
        let mut r = 7u32;
        (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                r = r.wrapping_mul(1664525).wrapping_add(1013904223);
                let v = match (x / 40 + y / 30) % 4 {
                    0 => r >> 8,
                    1 => if x % 7 == 0 || y % 5 == 0 { 0xffffff } else { 0x202020 },
                    2 => ((x * 255 / w) | (y * 255 / h) << 8 | ((x + y) % 256) << 16) as u32,
                    _ => 0x20c0f0,
                };
                // Two more bits for each colour: white stays white.
                let more = |c: u32| (c & 0xff) << 2 | (c & 0xff) >> 6;
                let v = if ten { more(v) | more(v >> 8) << 10 | more(v >> 16) << 20 } else { v & 0xffffff };
                v.to_le_bytes()
            })
            .collect()
    }

    fn picture(v: &mut [u8], w: usize, h: usize) -> Picture {
        Picture { y: v.as_mut_ptr(), uv: unsafe { v.as_mut_ptr().add(w * h) }, strides: (w, w), w, h, at: Place::Ram }
    }

    #[test]
    fn same_as_the_processor() {
        let _one = ONE.lock();
        let Some(cards) = soft() else { return };
        let mut card: Option<Card> = None;
        let mut cards = Some(cards);
        // From, to, the part of it, the turn, and the format.
        let all: [((usize, usize), (usize, usize), Option<(usize, usize, usize, usize)>, u32, &[u8; 4]); 14] = [
            ((640, 400), (640, 400), None, 0, b"XR24"),
            ((640, 400), (576, 360), None, 0, b"XR24"),
            ((640, 400), (432, 270), None, 0, b"AR24"),
            ((640, 400), (288, 180), None, 0, b"XB24"),
            ((640, 400), (512, 320), None, 0, b"XR30"),
            ((640, 400), (640, 400), None, 0, b"XB30"),
            ((320, 200), (640, 400), None, 0, b"XR24"),
            // Bars on both sides, and above and below.
            ((400, 400), (640, 360), None, 0, b"XR24"),
            ((640, 240), (640, 360), None, 0, b"XR24"),
            // A window in a larger picture, with an odd size.
            ((640, 400), (300, 200), Some((33, 21, 301, 201)), 0, b"XR24"),
            ((640, 400), (400, 640), None, 1, b"XR24"),
            ((640, 400), (640, 400), None, 2, b"XR24"),
            ((640, 400), (360, 576), None, 7, b"XR24"),
            ((640, 400), (576, 360), None, 4, b"XR24"),
        ];
        for ((w, h), (ow, oh), part, turn, name) in all {
            let part = part.unwrap_or((0, 0, w, h));
            let data = desk(w, h, name[2] == b'3');
            let fd = memory(&data);
            let s = Shared { planes: vec![(fd.as_raw_fd(), 0, w as u32 * 4)], fourcc: four(name), modifier: LINEAR, size: (w, h), part, turn };
            let c = card.get_or_insert_with(|| cards.take().unwrap().open(&s).unwrap());
            let (mut a, mut b) = (vec![1u8; ow * oh * 3 / 2], vec![2u8; ow * oh * 3 / 2]);
            c.convert(&s, &picture(&mut a, ow, oh)).unwrap();
            let order = match name {
                b"XB24" => Order::Rgbx,
                b"XR30" => Order::Blue10,
                b"XB30" => Order::Red10,
                _ => Order::Bgrx,
            };
            let img = Image { data: &data[(part.1 * w + part.0) * 4..], stride: w * 4, w: part.2, h: part.3, order, turn };
            Converter::new().convert(&img, &picture(&mut b, ow, oh));
            let off: Vec<u8> = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).collect();
            let (most, mean) = (*off.iter().max().unwrap(), off.iter().map(|v| *v as f64).sum::<f64>() / off.len() as f64);
            println!("{} {w} x {h} to {ow} x {oh}, turn {turn}: off by {most} at most, {mean:.3} in the mean", String::from_utf8_lossy(name));
            assert!(most <= 1 && mean < 0.2);
            // The copy for a later start.
            let k = c.keep(&s).unwrap();
            let mut d = vec![0u8; ow * oh * 3 / 2];
            Converter::new().convert(&Image { data: &k.0, stride: k.1 * 4, w: k.1, h: k.2, order: k.3, turn }, &picture(&mut d, ow, oh));
            assert!(d.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) <= 1));
        }
    }

    /// Nothing here is a picture of a card. Each error must come back, and must not end the program.
    #[test]
    fn wrong_pictures() {
        let _one = ONE.lock();
        let Some(cards) = soft() else { return };
        let fd = memory(&[0; 64 * 64 * 4]);
        let good = Shared { planes: vec![(fd.as_raw_fd(), 0, 256)], fourcc: four(b"XR24"), modifier: LINEAR, size: (64, 64), part: (0, 0, 64, 64), turn: 0 };
        assert!(cards.open(&Shared { modifier: 0x0300_0000_0060_6014, ..good.clone() }).is_err());
        let mut c = soft().unwrap().open(&good).unwrap();
        let mut v = vec![0u8; 64 * 96];
        for s in [Shared { planes: vec![(-1, 0, 256)], ..good.clone() }, Shared { planes: vec![], ..good.clone() }, Shared { fourcc: 77, ..good.clone() }] {
            assert!(c.convert(&s, &picture(&mut v, 64, 64)).is_err());
        }
        c.convert(&good, &picture(&mut v, 64, 64)).unwrap();
        assert!(v[..64 * 64].iter().all(|b| *b == 16) && v[64 * 64..].iter().all(|b| *b == 128));
    }

    /// The way to the encoder of NVIDIA. For a PC with such a card, or with something that acts like its libraries.
    #[test]
    fn straight_to_the_encoder() {
        let _one = ONE.lock();
        let Some(cards) = soft() else { return };
        let data = desk(640, 400, false);
        let fd = memory(&data);
        let s = Shared { planes: vec![(fd.as_raw_fd(), 0, 2560)], fourcc: four(b"XR24"), modifier: LINEAR, size: (640, 400), part: (0, 0, 640, 400), turn: 0 };
        let mut c = cards.open(&s).unwrap();
        let Some(cuda) = c.cuda.clone() else { return println!("no CUDA here, so there is no test: {}", c.no_cuda) };
        for (w, h) in [(576, 360), (640, 400), (430, 270)] {
            let f = crate::av::Frame::on_card(&crate::av::Buffer::pool(&cuda.device, w as u32, h as u32, 2).unwrap()).unwrap();
            let there = Picture { y: f.data[0], uv: f.data[1], strides: (f.linesize[0] as usize, f.linesize[1] as usize), w, h, at: Place::Cuda };
            for _ in 0..3 {
                c.convert(&s, &there).unwrap();
                c.same_there(&there).unwrap();
            }
            // A picture from RAM on its way there and back.
            let (mut a, mut b) = (desk(w, h, false)[..w * h * 3 / 2].to_vec(), vec![0; w * h * 3 / 2]);
            assert!(cuda.move_picture(&picture(&mut a, w, h), &there).is_ok() && cuda.move_picture(&there, &picture(&mut b, w, h)).is_ok() && a == b);
            assert!(c.same_there(&there).is_err());
            println!("{w} x {h}: the same picture on the card and in RAM");
        }
    }

    /// The way into the surface of AMD and Intel. The surface is normal memory here.
    #[test]
    fn into_a_surface() {
        let _one = ONE.lock();
        let Some(cards) = soft() else { return };
        let data = desk(640, 400, false);
        let fd = memory(&data);
        let s = Shared { planes: vec![(fd.as_raw_fd(), 0, 2560)], fourcc: four(b"XR24"), modifier: LINEAR, size: (640, 400), part: (0, 0, 640, 400), turn: 0 };
        let mut c = cards.open(&s).unwrap();
        for (w, h) in [(576usize, 360usize), (640, 400)] {
            let mut ram = vec![0u8; w * h * 3 / 2];
            c.convert(&s, &picture(&mut ram, w, h)).unwrap();
            // Lines with 704 bytes, and the colour behind some more lines, as drivers do it.
            let (pitch, colour) = (704, 704 * 416);
            let to = memory(&vec![7; colour + pitch * 208]);
            let plane = |offset: usize, f: &[u8; 4]| av::Plane { fd: to.as_raw_fd(), offset: offset as u32, pitch: pitch as u32, modifier: LINEAR, fourcc: four(f) };
            c.fill(&[plane(0, b"R8  "), plane(colour, b"GR88")]).unwrap();
            let mut got = vec![0u8; colour + pitch * 208];
            assert_eq!(unsafe { libc::pread(to.as_raw_fd(), got.as_mut_ptr() as *mut c_void, got.len(), 0) }, got.len() as isize);
            assert!((0..h).all(|y| got[y * pitch..][..w] == ram[y * w..][..w]), "brightness");
            assert!((0..h / 2).all(|y| got[colour + y * pitch..][..w] == ram[(h + y) * w..][..w]), "colour");
            // Nothing beside it changed.
            assert!((0..h).all(|y| got[y * pitch + w..(y + 1) * pitch].iter().all(|b| *b == 7)));
            assert!(c.fill(&[plane(0, b"R8  ")]).is_err());
        }
    }
}
