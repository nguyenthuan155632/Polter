//! EGL and OpenGL ES, loaded at run time, for the NVENC side of the DMA-BUF route: a DMA-BUF
//! picture is imported as an EGLImage on the NVIDIA GPU's EGL device, sampled as a texture, and
//! a fragment shader writes the encoder's input picture (NV12, or planar 10-bit 4:4:4) into an
//! 8-bit texture laid out byte for byte like the buffer the CPU path fills. CUDA then copies that
//! texture into the encoder's input (see `nvenc.rs`).
//!
//! The shader does what the CPU converter does, with the same integers: BT.709 in video or full
//! range, 4:2:0 chroma from the average of each 2x2 block, and nearest-pixel scaling to the
//! session size (the size ladder and the viewer's size limit), so a stream looks the same
//! whichever way its pictures arrive. The 4:4:4 samples are computed in floating point as the
//! CPU computes them, equal within one step of rounding.
//!
//! Every GL object belongs to one context of one session, used on the encoder thread only, and
//! made current around each use; images and textures are kept per buffer (a capture cycles
//! through a few) and released with the session.

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;

use super::dmabuf::{
    rgb_swapped, DmaBufFrame, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XRGB8888,
};
use super::gpu::Library;

pub(crate) type EGLDisplay = *mut c_void;
pub(crate) type EGLContext = *mut c_void;
pub(crate) type EGLImage = *mut c_void;
pub(crate) type EGLDeviceEXT = *mut c_void;
pub(crate) type EGLint = i32;
pub(crate) type EGLBoolean = c_uint;
pub(crate) type EGLenum = c_uint;
pub(crate) type EGLAttrib = isize;
pub(crate) type GLuint = c_uint;
pub(crate) type GLenum = c_uint;
pub(crate) type GLint = c_int;
pub(crate) type GLsizei = c_int;

const EGL_SUCCESS: EGLint = 0x3000;
const EGL_NONE: EGLint = 0x3038;
const EGL_EXTENSIONS: EGLint = 0x3055;
const EGL_HEIGHT: EGLint = 0x3056;
const EGL_WIDTH: EGLint = 0x3057;
const EGL_OPENGL_ES_API: EGLenum = 0x30A0;
const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;
const EGL_PLATFORM_DEVICE_EXT: EGLenum = 0x313F;
const EGL_DRM_DEVICE_FILE_EXT: EGLint = 0x3233;
const EGL_CUDA_DEVICE_NV: EGLint = 0x323A;
const EGL_DRM_RENDER_NODE_FILE_EXT: EGLint = 0x3377;
const EGL_LINUX_DMA_BUF_EXT: EGLenum = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: EGLint = 0x3271;
/// `EGL_GL_TEXTURE_2D`: an image of a GL texture (tests on a real driver without DMA-BUF).
#[cfg(test)]
pub(crate) const EGL_GL_TEXTURE_2D: EGLenum = 0x30B1;
/// FD, offset, pitch, modifier low and high bits of each of the four planes.
const PLANE_ATTRIBS: [[EGLint; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];

pub(crate) const GL_TEXTURE_2D: GLenum = 0x0DE1;
const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
const GL_TEXTURE_WRAP_S: GLenum = 0x2802;
const GL_TEXTURE_WRAP_T: GLenum = 0x2803;
const GL_NEAREST: GLint = 0x2600;
const GL_CLAMP_TO_EDGE: GLint = 0x812F;
const GL_R8: GLenum = 0x8229;
#[cfg(test)]
const GL_RGBA8: GLenum = 0x8058;
#[cfg(test)]
const GL_RGBA: GLenum = 0x1908;
#[cfg(test)]
const GL_UNSIGNED_BYTE: GLenum = 0x1401;
const GL_FRAMEBUFFER: GLenum = 0x8D40;
const GL_COLOR_ATTACHMENT0: GLenum = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
const GL_FRAGMENT_SHADER: GLenum = 0x8B30;
const GL_VERTEX_SHADER: GLenum = 0x8B31;
const GL_COMPILE_STATUS: GLenum = 0x8B81;
const GL_LINK_STATUS: GLenum = 0x8B82;
const GL_INFO_LOG_LENGTH: GLenum = 0x8B84;
const GL_TRIANGLES: GLenum = 0x0004;
const GL_TEXTURE0: GLenum = 0x84C0;
const GL_MAX_TEXTURE_SIZE: GLenum = 0x0D33;
const GL_EXTENSIONS: GLenum = 0x1F03;
const GL_NO_ERROR: GLenum = 0;

/// File names of the EGL and OpenGL ES libraries; tests point them at a stand-in.
#[derive(Debug, Clone)]
pub(crate) struct EglLibNames {
    pub egl: String,
    pub gles: String,
}

impl EglLibNames {
    /// The names the GL vendor-neutral dispatch libraries (libglvnd) install.
    pub(crate) fn host() -> EglLibNames {
        EglLibNames {
            egl: "libEGL.so.1".into(),
            gles: "libGLESv2.so.2".into(),
        }
    }
}

/// OpenGL ES entry points.
struct Gl {
    get_error: unsafe extern "C" fn() -> GLenum,
    get_string: unsafe extern "C" fn(GLenum) -> *const u8,
    get_integerv: unsafe extern "C" fn(GLenum, *mut GLint),
    gen_textures: unsafe extern "C" fn(GLsizei, *mut GLuint),
    delete_textures: unsafe extern "C" fn(GLsizei, *const GLuint),
    bind_texture: unsafe extern "C" fn(GLenum, GLuint),
    active_texture: unsafe extern "C" fn(GLenum),
    tex_parameteri: unsafe extern "C" fn(GLenum, GLenum, GLint),
    tex_storage_2d: unsafe extern "C" fn(GLenum, GLsizei, GLenum, GLsizei, GLsizei),
    gen_framebuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    delete_framebuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    bind_framebuffer: unsafe extern "C" fn(GLenum, GLuint),
    framebuffer_texture_2d: unsafe extern "C" fn(GLenum, GLenum, GLenum, GLuint, GLint),
    check_framebuffer_status: unsafe extern "C" fn(GLenum) -> GLenum,
    create_shader: unsafe extern "C" fn(GLenum) -> GLuint,
    shader_source: unsafe extern "C" fn(GLuint, GLsizei, *const *const c_char, *const GLint),
    compile_shader: unsafe extern "C" fn(GLuint),
    get_shaderiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    get_shader_info_log: unsafe extern "C" fn(GLuint, GLsizei, *mut GLsizei, *mut c_char),
    delete_shader: unsafe extern "C" fn(GLuint),
    create_program: unsafe extern "C" fn() -> GLuint,
    attach_shader: unsafe extern "C" fn(GLuint, GLuint),
    link_program: unsafe extern "C" fn(GLuint),
    get_programiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    get_program_info_log: unsafe extern "C" fn(GLuint, GLsizei, *mut GLsizei, *mut c_char),
    delete_program: unsafe extern "C" fn(GLuint),
    use_program: unsafe extern "C" fn(GLuint),
    get_uniform_location: unsafe extern "C" fn(GLuint, *const c_char) -> GLint,
    uniform_1i: unsafe extern "C" fn(GLint, GLint),
    uniform_2i: unsafe extern "C" fn(GLint, GLint, GLint),
    viewport: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei),
    draw_arrays: unsafe extern "C" fn(GLenum, GLint, GLsizei),
    #[cfg(test)]
    tex_image_2d: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLint,
        GLenum,
        GLenum,
        *const c_void,
    ),
    #[cfg(test)]
    read_pixels: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *mut c_void),
    #[cfg(test)]
    finish: unsafe extern "C" fn(),
}

/// EGL and GL entry points.
pub(crate) struct EglLibs {
    query_string: unsafe extern "C" fn(EGLDisplay, EGLint) -> *const c_char,
    get_platform_display:
        unsafe extern "C" fn(EGLenum, *mut c_void, *const EGLAttrib) -> EGLDisplay,
    initialize: unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean,
    terminate: unsafe extern "C" fn(EGLDisplay) -> EGLBoolean,
    bind_api: unsafe extern "C" fn(EGLenum) -> EGLBoolean,
    create_context:
        unsafe extern "C" fn(EGLDisplay, *mut c_void, EGLContext, *const EGLint) -> EGLContext,
    destroy_context: unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean,
    make_current:
        unsafe extern "C" fn(EGLDisplay, *mut c_void, *mut c_void, EGLContext) -> EGLBoolean,
    get_error: unsafe extern "C" fn() -> EGLint,
    create_image: unsafe extern "C" fn(
        EGLDisplay,
        EGLContext,
        EGLenum,
        *mut c_void,
        *const EGLAttrib,
    ) -> EGLImage,
    destroy_image: unsafe extern "C" fn(EGLDisplay, EGLImage) -> EGLBoolean,
    query_devices:
        Option<unsafe extern "C" fn(EGLint, *mut EGLDeviceEXT, *mut EGLint) -> EGLBoolean>,
    query_device_string: Option<unsafe extern "C" fn(EGLDeviceEXT, EGLint) -> *const c_char>,
    query_device_attrib:
        Option<unsafe extern "C" fn(EGLDeviceEXT, EGLint, *mut EGLAttrib) -> EGLBoolean>,
    query_dmabuf_formats:
        Option<unsafe extern "C" fn(EGLDisplay, EGLint, *mut EGLint, *mut EGLint) -> EGLBoolean>,
    query_dmabuf_modifiers: Option<
        unsafe extern "C" fn(
            EGLDisplay,
            EGLint,
            EGLint,
            *mut u64,
            *mut EGLBoolean,
            *mut EGLint,
        ) -> EGLBoolean,
    >,
    image_target_texture: Option<unsafe extern "C" fn(GLenum, *mut c_void)>,
    gl: Gl,
    /// Never closed: EGL drivers (Mesa's, NVIDIA's) leave thread and exit handlers behind that
    /// crash once their code is unloaded. The host loads them once per process.
    _gles: std::mem::ManuallyDrop<Library>,
    _egl: std::mem::ManuallyDrop<Library>,
}

/// Whether a space-separated extension list names `name`.
fn has_extension(list: *const c_char, name: &str) -> bool {
    if list.is_null() {
        return false;
    }
    // SAFETY: EGL and GL extension strings are NUL-terminated and live as long as the display
    // or context; read right away.
    let list = unsafe { CStr::from_ptr(list) }.to_string_lossy();
    list.split_ascii_whitespace().any(|e| e == name)
}

impl EglLibs {
    /// Loads both libraries and the entry points this code calls.
    pub(crate) fn load(names: &EglLibNames) -> Result<Arc<EglLibs>, String> {
        let egl = Library::open(&names.egl).map_err(|e| format!("{e} (install libegl1)"))?;
        let gles = Library::open(&names.gles).map_err(|e| format!("{e} (install libgles2)"))?;
        // SAFETY: each type is the C prototype of the named EGL 1.5 / OpenGL ES 3.0 function.
        unsafe {
            let get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void =
                egl.function("eglGetProcAddress")?;
            let ext = |name: &str| -> *mut c_void {
                let c = CString::new(name).expect("no NUL in a symbol name");
                get_proc_address(c.as_ptr())
            };
            macro_rules! optional {
                ($name:literal) => {{
                    let p = ext($name);
                    // SAFETY: a non-null pointer from eglGetProcAddress is the named function,
                    // whose prototype is the field's type.
                    (!p.is_null()).then(|| std::mem::transmute_copy(&p))
                }};
            }
            let gl = Gl {
                get_error: gles.function("glGetError")?,
                get_string: gles.function("glGetString")?,
                get_integerv: gles.function("glGetIntegerv")?,
                gen_textures: gles.function("glGenTextures")?,
                delete_textures: gles.function("glDeleteTextures")?,
                bind_texture: gles.function("glBindTexture")?,
                active_texture: gles.function("glActiveTexture")?,
                tex_parameteri: gles.function("glTexParameteri")?,
                tex_storage_2d: gles.function("glTexStorage2D")?,
                gen_framebuffers: gles.function("glGenFramebuffers")?,
                delete_framebuffers: gles.function("glDeleteFramebuffers")?,
                bind_framebuffer: gles.function("glBindFramebuffer")?,
                framebuffer_texture_2d: gles.function("glFramebufferTexture2D")?,
                check_framebuffer_status: gles.function("glCheckFramebufferStatus")?,
                create_shader: gles.function("glCreateShader")?,
                shader_source: gles.function("glShaderSource")?,
                compile_shader: gles.function("glCompileShader")?,
                get_shaderiv: gles.function("glGetShaderiv")?,
                get_shader_info_log: gles.function("glGetShaderInfoLog")?,
                delete_shader: gles.function("glDeleteShader")?,
                create_program: gles.function("glCreateProgram")?,
                attach_shader: gles.function("glAttachShader")?,
                link_program: gles.function("glLinkProgram")?,
                get_programiv: gles.function("glGetProgramiv")?,
                get_program_info_log: gles.function("glGetProgramInfoLog")?,
                delete_program: gles.function("glDeleteProgram")?,
                use_program: gles.function("glUseProgram")?,
                get_uniform_location: gles.function("glGetUniformLocation")?,
                uniform_1i: gles.function("glUniform1i")?,
                uniform_2i: gles.function("glUniform2i")?,
                viewport: gles.function("glViewport")?,
                draw_arrays: gles.function("glDrawArrays")?,
                #[cfg(test)]
                tex_image_2d: gles.function("glTexImage2D")?,
                #[cfg(test)]
                read_pixels: gles.function("glReadPixels")?,
                #[cfg(test)]
                finish: gles.function("glFinish")?,
            };
            Ok(Arc::new(EglLibs {
                query_string: egl.function("eglQueryString")?,
                get_platform_display: egl.function("eglGetPlatformDisplay")?,
                initialize: egl.function("eglInitialize")?,
                terminate: egl.function("eglTerminate")?,
                bind_api: egl.function("eglBindAPI")?,
                create_context: egl.function("eglCreateContext")?,
                destroy_context: egl.function("eglDestroyContext")?,
                make_current: egl.function("eglMakeCurrent")?,
                get_error: egl.function("eglGetError")?,
                create_image: egl.function("eglCreateImage")?,
                destroy_image: egl.function("eglDestroyImage")?,
                query_devices: optional!("eglQueryDevicesEXT"),
                query_device_string: optional!("eglQueryDeviceStringEXT"),
                query_device_attrib: optional!("eglQueryDeviceAttribEXT"),
                query_dmabuf_formats: optional!("eglQueryDmaBufFormatsEXT"),
                query_dmabuf_modifiers: optional!("eglQueryDmaBufModifiersEXT"),
                image_target_texture: optional!("glEGLImageTargetTexture2DOES"),
                gl,
                _gles: std::mem::ManuallyDrop::new(gles),
                _egl: std::mem::ManuallyDrop::new(egl),
            }))
        }
    }

    /// The last EGL error, as text.
    fn error(&self) -> String {
        // SAFETY: no arguments; reads this thread's error.
        let e = unsafe { (self.get_error)() };
        if e == EGL_SUCCESS {
            "no EGL error".into()
        } else {
            format!("EGL error {e:#x}")
        }
    }

    /// The EGL devices (GPUs, and software renderers) with what this code needs to know of
    /// each. Needs EGL_EXT_device_enumeration and EGL_EXT_platform_device.
    pub(crate) fn devices(&self) -> Result<Vec<EglDevice>, String> {
        // SAFETY: the client extension string of no display.
        let client = unsafe { (self.query_string)(std::ptr::null_mut(), EGL_EXTENSIONS) };
        let (Some(query_devices), Some(query_string), true) = (
            self.query_devices,
            self.query_device_string,
            has_extension(client, "EGL_EXT_platform_device"),
        ) else {
            return Err("EGL cannot list GPUs (no EGL_EXT_device_enumeration or \
                        EGL_EXT_platform_device)"
                .into());
        };
        let mut handles = [std::ptr::null_mut(); 16];
        let mut count: EGLint = 0;
        // SAFETY: the array has room for the number passed.
        if unsafe { query_devices(handles.len() as EGLint, handles.as_mut_ptr(), &mut count) } == 0
        {
            return Err(format!("eglQueryDevicesEXT failed ({})", self.error()));
        }
        let count = (count.max(0) as usize).min(handles.len());
        let mut devices = Vec::new();
        for &handle in &handles[..count] {
            // SAFETY: a device EGL listed; the strings are read right away.
            let extensions = unsafe { query_string(handle, EGL_EXTENSIONS) };
            let string = |name: EGLint| -> Option<PathBuf> {
                // SAFETY: as above.
                let p = unsafe { query_string(handle, name) };
                // SAFETY: non-null, NUL-terminated, owned by EGL.
                (!p.is_null())
                    .then(|| PathBuf::from(unsafe { CStr::from_ptr(p) }.to_string_lossy().as_ref()))
            };
            let node = if has_extension(extensions, "EGL_EXT_device_drm_render_node") {
                string(EGL_DRM_RENDER_NODE_FILE_EXT)
            } else {
                None
            }
            .or_else(|| {
                has_extension(extensions, "EGL_EXT_device_drm")
                    .then(|| string(EGL_DRM_DEVICE_FILE_EXT))
                    .flatten()
            });
            let cuda = match self.query_device_attrib {
                Some(attrib) if has_extension(extensions, "EGL_NV_device_cuda") => {
                    let mut value: EGLAttrib = -1;
                    // SAFETY: a listed device; out pointer to a local.
                    let ok = unsafe { attrib(handle, EGL_CUDA_DEVICE_NV, &mut value) } != 0;
                    (ok && value >= 0).then_some(value as i32)
                }
                _ => None,
            };
            devices.push(EglDevice { handle, cuda, node });
        }
        Ok(devices)
    }
}

/// One EGL device.
#[derive(Debug, Clone)]
pub(crate) struct EglDevice {
    handle: EGLDeviceEXT,
    /// Its CUDA device (`EGL_NV_device_cuda`): an NVIDIA GPU.
    pub cuda: Option<i32>,
    /// Its DRM node, the render node when EGL names it.
    pub node: Option<PathBuf>,
}

/// An initialized EGL display on one device. Contexts and images made on it hold it.
pub(crate) struct EglDisplay {
    libs: Arc<EglLibs>,
    dpy: EGLDisplay,
}

// SAFETY: EGL display handles may be used from any thread (EGL 1.5, 3.0); the GL state that is
// per thread (the current context) is handled by the users.
unsafe impl Send for EglDisplay {}
// SAFETY: as above; nothing here changes after creation.
unsafe impl Sync for EglDisplay {}

impl EglDisplay {
    /// Initializes the display of `device` and checks it imports DMA-BUF pictures (with
    /// modifiers) into contexts that need no surface and no config.
    pub(crate) fn open(libs: &Arc<EglLibs>, device: &EglDevice) -> Result<Arc<EglDisplay>, String> {
        let attribs = [EGL_NONE as EGLAttrib];
        // SAFETY: a device from eglQueryDevicesEXT; the attribute list ends with EGL_NONE.
        let dpy = unsafe {
            (libs.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, device.handle, attribs.as_ptr())
        };
        if dpy.is_null() {
            return Err(format!("eglGetPlatformDisplay failed ({})", libs.error()));
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: a display from eglGetPlatformDisplay; out pointers to locals.
        if unsafe { (libs.initialize)(dpy, &mut major, &mut minor) } == 0 {
            return Err(format!("eglInitialize failed ({})", libs.error()));
        }
        let display = Arc::new(EglDisplay {
            libs: Arc::clone(libs),
            dpy,
        });
        // SAFETY: an initialized display.
        let extensions = unsafe { (libs.query_string)(dpy, EGL_EXTENSIONS) };
        for needed in [
            "EGL_EXT_image_dma_buf_import",
            "EGL_EXT_image_dma_buf_import_modifiers",
            "EGL_KHR_surfaceless_context",
            "EGL_KHR_no_config_context",
        ] {
            if !has_extension(extensions, needed) {
                return Err(format!("EGL {major}.{minor} on this GPU has no {needed}"));
            }
        }
        if (major, minor) < (1, 5) {
            return Err(format!("EGL {major}.{minor} is older than 1.5"));
        }
        Ok(display)
    }

    /// An EGL display that tests open on whatever device a real driver offers (no DMA-BUF
    /// import needed).
    #[cfg(test)]
    pub(crate) fn open_any(
        libs: &Arc<EglLibs>,
        device: &EglDevice,
    ) -> Result<Arc<EglDisplay>, String> {
        let attribs = [EGL_NONE as EGLAttrib];
        // SAFETY: as in `open`.
        let dpy = unsafe {
            (libs.get_platform_display)(EGL_PLATFORM_DEVICE_EXT, device.handle, attribs.as_ptr())
        };
        let (mut major, mut minor) = (0, 0);
        // SAFETY: as in `open`.
        if dpy.is_null() || unsafe { (libs.initialize)(dpy, &mut major, &mut minor) } == 0 {
            return Err(format!("no EGL display ({})", libs.error()));
        }
        Ok(Arc::new(EglDisplay {
            libs: Arc::clone(libs),
            dpy,
        }))
    }

    /// Per 32-bit RGB DRM format the display imports, the modifiers a texture can be made of
    /// (not only as an external image), linear last.
    pub(crate) fn dmabuf_layouts(&self) -> Vec<(u32, Vec<u64>)> {
        let libs = &self.libs;
        let (Some(formats_fn), Some(modifiers_fn)) =
            (libs.query_dmabuf_formats, libs.query_dmabuf_modifiers)
        else {
            return Vec::new();
        };
        let mut count: EGLint = 0;
        // SAFETY: an initialized display; with a size of 0 only the count is written.
        if unsafe { formats_fn(self.dpy, 0, std::ptr::null_mut(), &mut count) } == 0 {
            return Vec::new();
        }
        let mut formats = vec![0 as EGLint; count.clamp(0, 512) as usize];
        // SAFETY: the array has room for the number passed.
        if unsafe {
            formats_fn(
                self.dpy,
                formats.len() as EGLint,
                formats.as_mut_ptr(),
                &mut count,
            )
        } == 0
        {
            return Vec::new();
        }
        formats.truncate(count.max(0) as usize);
        let mut out = Vec::new();
        for fourcc in [DRM_FORMAT_XRGB8888, DRM_FORMAT_XBGR8888] {
            if !formats.contains(&(fourcc as EGLint)) {
                continue;
            }
            let mut n: EGLint = 0;
            // SAFETY: as above, count only.
            let ok = unsafe {
                modifiers_fn(
                    self.dpy,
                    fourcc as EGLint,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut n,
                )
            };
            if ok == 0 || n <= 0 {
                continue;
            }
            let mut mods = vec![0u64; n.min(256) as usize];
            let mut external = vec![0 as EGLBoolean; mods.len()];
            // SAFETY: both arrays have room for the number passed.
            let ok = unsafe {
                modifiers_fn(
                    self.dpy,
                    fourcc as EGLint,
                    mods.len() as EGLint,
                    mods.as_mut_ptr(),
                    external.as_mut_ptr(),
                    &mut n,
                )
            };
            if ok == 0 {
                continue;
            }
            let n = (n.max(0) as usize).min(mods.len());
            let mut usable: Vec<u64> = mods[..n]
                .iter()
                .zip(&external[..n])
                .filter(|(m, ext)| **ext == 0 && **m != DRM_FORMAT_MOD_INVALID)
                .map(|(m, _)| *m)
                .collect();
            // Tiled layouts first: they are what the GPU renders fastest into.
            usable.sort_by_key(|m| *m == DRM_FORMAT_MOD_LINEAR);
            usable.dedup();
            if !usable.is_empty() {
                out.push((fourcc, usable));
            }
        }
        out
    }
}

impl Drop for EglDisplay {
    fn drop(&mut self) {
        // SAFETY: every context and image holds the display, so none is left; terminated once.
        unsafe { (self.libs.terminate)(self.dpy) };
    }
}

/// The input picture the shader writes, in the encoder's input layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputLayout {
    /// NV12: `height` luma rows of `width` bytes, then `height / 2` rows of interleaved Cb, Cr.
    Nv12,
    /// Three planes (Y, Cb, Cr) of `height` rows of `width` little-endian 16-bit samples with
    /// the 10-bit value in the high bits (NVENC `YUV444_10BIT`).
    Yuv444P10,
}

impl OutputLayout {
    /// Bytes per row and rows of the output texture for a `width` x `height` picture.
    pub(crate) fn texture_size(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            OutputLayout::Nv12 => (width, height * 3 / 2),
            OutputLayout::Yuv444P10 => (width * 2, height * 3),
        }
    }
}

const VERTEX_SHADER: &str = "#version 300 es
void main() {
    // One triangle over the whole target.
    vec2 p = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);
    gl_Position = vec4(p, 0.0, 1.0);
}
";

/// The fragment shader: the CPU converter of `gpu.rs` and `backend.rs`, per output byte.
fn fragment_shader(layout: OutputLayout) -> String {
    let main = match layout {
        OutputLayout::Nv12 => {
            "
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    int v;
    if (p.y < dst_size.y) {
        v = luma(rgb(p.x, p.y));
    } else {
        int x = p.x & ~1;
        int y = (p.y - dst_size.y) * 2;
        ivec2 uv = chroma(rgb(x, y) + rgb(x + 1, y) + rgb(x, y + 1) + rgb(x + 1, y + 1));
        v = (p.x & 1) == 0 ? uv.x : uv.y;
    }
    color = vec4(float(v) / 255.0, 0.0, 0.0, 1.0);
}
"
        }
        OutputLayout::Yuv444P10 => {
            "
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    int plane = p.y / dst_size.y;
    vec3 c = vec3(rgb(p.x >> 1, p.y - plane * dst_size.y)) / 255.0;
    const float KR = 0.2126;
    const float KB = 0.0722;
    float y = KR * c.r + (1.0 - KR - KB) * c.g + KB * c.b;
    float cb = (c.b - y) / (2.0 * (1.0 - KB));
    float cr = (c.r - y) / (2.0 * (1.0 - KR));
    vec3 s = full != 0
        ? vec3(1023.0 * y, 1023.0 * cb + 512.0, 1023.0 * cr + 512.0)
        : vec3(876.0 * y + 64.0, 896.0 * cb + 512.0, 896.0 * cr + 512.0);
    int value = int(clamp(floor(s[plane] + 0.5), 0.0, 1023.0)) << 6;
    int v = (p.x & 1) == 0 ? (value & 255) : (value >> 8);
    color = vec4(float(v) / 255.0, 0.0, 0.0, 1.0);
}
"
        }
    };
    format!(
        "#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
uniform sampler2D src;
uniform ivec2 src_size;
uniform ivec2 dst_size;
uniform int full;
out vec4 color;

// R, G, B (0-255) of picture pixel (x, y): the source pixel nearest-pixel scaling picks.
ivec3 rgb(int x, int y) {{
    int sx = min(min(x, dst_size.x - 1) * src_size.x / dst_size.x, src_size.x - 1);
    int sy = min(min(y, dst_size.y - 1) * src_size.y / dst_size.y, src_size.y - 1);
    return ivec3(floor(texelFetch(src, ivec2(sx, sy), 0).rgb * 255.0 + 0.5));
}}

// BT.709 luma, 16-bit fixed point as `backend::luma` and `backend::luma_full`.
int luma(ivec3 c) {{
    if (full != 0) {{
        return (13933 * c.r + 46871 * c.g + 4732 * c.b + 32768) >> 16;
    }}
    return ((11966 * c.r + 40255 * c.g + 4064 * c.b + 32768) >> 16) + 16;
}}

// BT.709 Cb and Cr from the sums of a 2x2 block, as `gpu::chroma_of`.
ivec2 chroma(ivec3 s) {{
    ivec2 uv = full != 0
        ? ivec2(-7509 * s.r - 25259 * s.g + 32768 * s.b, 32768 * s.r - 29764 * s.g - 3004 * s.b)
        : ivec2(-6596 * s.r - 22189 * s.g + 28785 * s.b, 28785 * s.r - 26145 * s.g - 2640 * s.b);
    return clamp(((uv + (1 << 17)) >> 18) + 128, 0, 255);
}}
{main}"
    )
}

/// What identifies an imported buffer: the same buffer in the same layout imports once.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImportKey {
    /// Device and inode of the first plane's buffer.
    file: (u64, u64),
    fourcc: u32,
    modifier: u64,
    width: u32,
    height: u32,
    /// Offset and pitch of each plane.
    layout: Vec<(u32, u32)>,
}

impl ImportKey {
    fn of(frame: &DmaBufFrame) -> Option<ImportKey> {
        let fd = frame.planes.first()?.fd.as_raw_fd();
        // SAFETY: fstat writes into a live, zeroed stat struct; a bad descriptor only fails.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return None;
        }
        Some(ImportKey {
            file: (st.st_dev as u64, st.st_ino as u64),
            fourcc: frame.fourcc,
            modifier: frame.modifier,
            width: frame.width,
            height: frame.height,
            layout: frame.planes.iter().map(|p| (p.offset, p.pitch)).collect(),
        })
    }
}

/// Imported buffers a session keeps: a capture cycles through a few.
const IMPORT_CACHE: usize = 8;

/// Makes a context current on this thread until dropped.
pub(crate) struct Current {
    display: Arc<EglDisplay>,
}

impl Drop for Current {
    fn drop(&mut self) {
        let null = std::ptr::null_mut();
        // SAFETY: releases this thread's current context (if any) on the display.
        unsafe { (self.display.libs.make_current)(self.display.dpy, null, null, null) };
    }
}

/// One session's converter: a GL context, the program, the output texture and its
/// framebuffer, and the imported buffers.
pub(crate) struct Converter {
    display: Arc<EglDisplay>,
    context: EGLContext,
    layout: OutputLayout,
    width: u32,
    height: u32,
    program: GLuint,
    output: GLuint,
    framebuffer: GLuint,
    src_size: GLint,
    /// Imported buffers and their textures, least recently used first.
    images: Vec<(ImportKey, EGLImage, GLuint)>,
}

// SAFETY: the converter is used by one thread at a time (the encoder thread), and its context is
// made current around each use and released after, so it is never current on two threads.
unsafe impl Send for Converter {}

impl Converter {
    /// A context on `display` that converts pictures into a `width` x `height` input picture
    /// in `layout`, in video range or full range.
    pub(crate) fn new(
        display: &Arc<EglDisplay>,
        layout: OutputLayout,
        width: u32,
        height: u32,
        full_range: bool,
    ) -> Result<Converter, String> {
        let libs = &display.libs;
        if libs.image_target_texture.is_none() {
            return Err("GL has no glEGLImageTargetTexture2DOES".into());
        }
        // SAFETY: binds the API on this thread, as eglCreateContext and eglMakeCurrent need.
        if unsafe { (libs.bind_api)(EGL_OPENGL_ES_API) } == 0 {
            return Err(format!("eglBindAPI(OpenGL ES) failed ({})", libs.error()));
        }
        let attribs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
        // SAFETY: an initialized display with EGL_KHR_no_config_context (no config); the
        // attribute list ends with EGL_NONE.
        let context = unsafe {
            (libs.create_context)(
                display.dpy,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                attribs.as_ptr(),
            )
        };
        if context.is_null() {
            return Err(format!(
                "eglCreateContext(OpenGL ES 3) failed ({})",
                libs.error()
            ));
        }
        let mut converter = Converter {
            display: Arc::clone(display),
            context,
            layout,
            width,
            height,
            program: 0,
            output: 0,
            framebuffer: 0,
            src_size: -1,
            images: Vec::new(),
        };
        let _current = converter.current()?;
        converter.build(full_range)?;
        Ok(converter)
    }

    fn gl(&self) -> &Gl {
        &self.display.libs.gl
    }

    /// The pending GL error, if any, as an error of `what`.
    fn gl_check(&self, what: &str) -> Result<(), String> {
        // SAFETY: a context is current.
        match unsafe { (self.gl().get_error)() } {
            GL_NO_ERROR => Ok(()),
            e => Err(format!("{what} failed (GL error {e:#x})")),
        }
    }

    /// Makes the context current on this thread until the guard drops.
    pub(crate) fn current(&self) -> Result<Current, String> {
        let libs = &self.display.libs;
        let null = std::ptr::null_mut();
        // SAFETY: the API binding is per thread; the context belongs to the display and is
        // current on no other thread (see the Send impl).
        let ok = unsafe {
            (libs.bind_api)(EGL_OPENGL_ES_API) != 0
                && (libs.make_current)(self.display.dpy, null, null, self.context) != 0
        };
        if !ok {
            return Err(format!("eglMakeCurrent failed ({})", libs.error()));
        }
        Ok(Current {
            display: Arc::clone(&self.display),
        })
    }

    /// The texture the picture is written into, `layout.texture_size` bytes by rows.
    pub(crate) fn output_texture(&self) -> GLuint {
        self.output
    }

    fn compile(&self, kind: GLenum, source: &str) -> Result<GLuint, String> {
        let gl = self.gl();
        // SAFETY: a context is current; the source pointer and length are live.
        unsafe {
            let shader = (gl.create_shader)(kind);
            if shader == 0 {
                return Err(self
                    .gl_check("glCreateShader")
                    .err()
                    .unwrap_or_else(|| "glCreateShader failed".into()));
            }
            let text = source.as_ptr().cast::<c_char>();
            let len = source.len() as GLint;
            (gl.shader_source)(shader, 1, &text, &len);
            (gl.compile_shader)(shader);
            let mut ok = 0;
            (gl.get_shaderiv)(shader, GL_COMPILE_STATUS, &mut ok);
            if ok == 0 {
                let log = self.info_log(shader, gl.get_shaderiv, gl.get_shader_info_log);
                (gl.delete_shader)(shader);
                return Err(format!("the conversion shader does not compile: {log}"));
            }
            Ok(shader)
        }
    }

    /// The info log of a shader or program.
    fn info_log(
        &self,
        object: GLuint,
        get: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
        log: unsafe extern "C" fn(GLuint, GLsizei, *mut GLsizei, *mut c_char),
    ) -> String {
        let mut len = 0;
        // SAFETY: a context is current; the buffer has the length passed.
        unsafe {
            get(object, GL_INFO_LOG_LENGTH, &mut len);
            let mut buf = vec![0u8; len.clamp(1, 4096) as usize];
            let mut written = 0;
            log(
                object,
                buf.len() as GLsizei,
                &mut written,
                buf.as_mut_ptr().cast(),
            );
            buf.truncate(written.clamp(0, buf.len() as GLsizei) as usize);
            String::from_utf8_lossy(&buf).trim().to_string()
        }
    }

    /// Builds the program, the output texture and its framebuffer. Called with the context
    /// current; whatever was made is released by `Drop` on failure.
    fn build(&mut self, full_range: bool) -> Result<(), String> {
        let libs = Arc::clone(&self.display.libs);
        let gl = &libs.gl;
        let (tex_w, tex_h) = self.layout.texture_size(self.width, self.height);
        // SAFETY: a context is current; every pointer passed is a live local.
        unsafe {
            let extensions = (gl.get_string)(GL_EXTENSIONS).cast::<c_char>();
            if !has_extension(extensions, "GL_OES_EGL_image") {
                return Err("GL has no GL_OES_EGL_image".into());
            }
            let mut max = 0;
            (gl.get_integerv)(GL_MAX_TEXTURE_SIZE, &mut max);
            if tex_w == 0 || tex_h == 0 || tex_w as GLint > max || tex_h as GLint > max {
                return Err(format!(
                    "a {tex_w}x{tex_h} texture is larger than GL's {max}"
                ));
            }
        }
        let vs = self.compile(GL_VERTEX_SHADER, VERTEX_SHADER)?;
        let fs = match self.compile(GL_FRAGMENT_SHADER, &fragment_shader(self.layout)) {
            Ok(fs) => fs,
            Err(e) => {
                // SAFETY: made above, deleted once.
                unsafe { (gl.delete_shader)(vs) };
                return Err(e);
            }
        };
        // SAFETY: a context is current; the shaders were made above and are deleted once (the
        // program keeps them while it lives).
        let program = unsafe {
            let program = (gl.create_program)();
            if program != 0 {
                (gl.attach_shader)(program, vs);
                (gl.attach_shader)(program, fs);
                (gl.link_program)(program);
            }
            (gl.delete_shader)(vs);
            (gl.delete_shader)(fs);
            program
        };
        if program == 0 {
            return Err("glCreateProgram failed".into());
        }
        self.program = program;
        let mut linked = 0;
        // SAFETY: a live program; out pointer to a local.
        unsafe { (gl.get_programiv)(program, GL_LINK_STATUS, &mut linked) };
        if linked == 0 {
            let log = self.info_log(program, gl.get_programiv, gl.get_program_info_log);
            return Err(format!("the conversion program does not link: {log}"));
        }
        let location = |name: &CStr| {
            // SAFETY: a linked program; the name is NUL-terminated.
            unsafe { (gl.get_uniform_location)(program, name.as_ptr()) }
        };
        let (src, dst, full) = (location(c"src"), location(c"dst_size"), location(c"full"));
        self.src_size = location(c"src_size");
        if src < 0 || dst < 0 || full < 0 || self.src_size < 0 {
            return Err("the conversion program lacks a uniform".into());
        }
        let (mut output, mut framebuffer) = (0, 0);
        // SAFETY: a context is current; out pointers to locals and fields.
        unsafe {
            (gl.use_program)(program);
            (gl.uniform_1i)(src, 0);
            (gl.uniform_2i)(dst, self.width as GLint, self.height as GLint);
            (gl.uniform_1i)(full, GLint::from(full_range));
            (gl.use_program)(0);
            (gl.gen_textures)(1, &mut output);
            self.output = output;
            if output == 0 {
                return Err(self
                    .gl_check("glGenTextures")
                    .err()
                    .unwrap_or_else(|| "glGenTextures gave no texture".into()));
            }
            (gl.bind_texture)(GL_TEXTURE_2D, output);
            (gl.tex_storage_2d)(GL_TEXTURE_2D, 1, GL_R8, tex_w as GLsizei, tex_h as GLsizei);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (gl.bind_texture)(GL_TEXTURE_2D, 0);
            (gl.gen_framebuffers)(1, &mut framebuffer);
            self.framebuffer = framebuffer;
            if framebuffer == 0 {
                return Err(self
                    .gl_check("glGenFramebuffers")
                    .err()
                    .unwrap_or_else(|| "glGenFramebuffers gave no framebuffer".into()));
            }
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, framebuffer);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                output,
                0,
            );
            let status = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            self.gl_check("setting up the conversion")?;
            if status != GL_FRAMEBUFFER_COMPLETE {
                return Err(format!(
                    "the output framebuffer is incomplete ({status:#x})"
                ));
            }
        }
        Ok(())
    }

    /// The texture of a DMA-BUF picture: imported before, or now. Called with the context
    /// current.
    fn imported(&mut self, frame: &DmaBufFrame) -> Result<GLuint, String> {
        let key = ImportKey::of(frame).ok_or("the picture's buffer is not open")?;
        if let Some(at) = self.images.iter().position(|(k, _, _)| *k == key) {
            let entry = self.images.remove(at);
            let texture = entry.2;
            self.images.push(entry);
            return Ok(texture);
        }
        let fourcc = match rgb_swapped(frame.fourcc) {
            Some(false) => DRM_FORMAT_XRGB8888,
            Some(true) => DRM_FORMAT_XBGR8888,
            None => return Err(format!("DRM format {:08x} is not 32-bit RGB", frame.fourcc)),
        };
        if frame.planes.is_empty() || frame.planes.len() > PLANE_ATTRIBS.len() {
            return Err(format!("{} planes", frame.planes.len()));
        }
        let mut attribs: Vec<EGLAttrib> = vec![
            EGL_WIDTH as EGLAttrib,
            frame.width as EGLAttrib,
            EGL_HEIGHT as EGLAttrib,
            frame.height as EGLAttrib,
            EGL_LINUX_DRM_FOURCC_EXT as EGLAttrib,
            fourcc as EGLAttrib,
        ];
        for (plane, names) in frame.planes.iter().zip(PLANE_ATTRIBS) {
            attribs.extend([
                names[0] as EGLAttrib,
                plane.fd.as_raw_fd() as EGLAttrib,
                names[1] as EGLAttrib,
                plane.offset as EGLAttrib,
                names[2] as EGLAttrib,
                plane.pitch as EGLAttrib,
            ]);
            if frame.modifier != DRM_FORMAT_MOD_INVALID {
                attribs.extend([
                    names[3] as EGLAttrib,
                    (frame.modifier & 0xffff_ffff) as EGLAttrib,
                    names[4] as EGLAttrib,
                    (frame.modifier >> 32) as EGLAttrib,
                ]);
            }
        }
        attribs.push(EGL_NONE as EGLAttrib);
        let libs = Arc::clone(&self.display.libs);
        // SAFETY: an initialized display; the attribute list ends with EGL_NONE and names
        // descriptors that are open for the call (EGL takes its own reference to the buffer).
        let image = unsafe {
            (libs.create_image)(
                self.display.dpy,
                std::ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                std::ptr::null_mut(),
                attribs.as_ptr(),
            )
        };
        if image.is_null() {
            return Err(format!("eglCreateImage(DMA-BUF) failed ({})", libs.error()));
        }
        let texture = match self.bind_image(image) {
            Ok(t) => t,
            Err(e) => {
                // SAFETY: made above, used by no texture, destroyed once.
                unsafe { (libs.destroy_image)(self.display.dpy, image) };
                return Err(e);
            }
        };
        if self.images.len() >= IMPORT_CACHE {
            let (_, old, old_texture) = self.images.remove(0);
            self.release_image(old, old_texture);
        }
        self.images.push((key, image, texture));
        Ok(texture)
    }

    /// A texture sampling `image`. Called with the context current.
    fn bind_image(&self, image: EGLImage) -> Result<GLuint, String> {
        let gl = self.gl();
        let Some(target_texture) = self.display.libs.image_target_texture else {
            return Err("GL has no glEGLImageTargetTexture2DOES".into());
        };
        let mut texture = 0;
        // SAFETY: a context is current; the image is live.
        unsafe {
            (gl.gen_textures)(1, &mut texture);
            if texture == 0 {
                let _ = self.gl_check("glGenTextures");
                return Err("glGenTextures gave no texture".into());
            }
            (gl.bind_texture)(GL_TEXTURE_2D, texture);
            target_texture(GL_TEXTURE_2D, image);
            // texelFetch needs a complete texture: one level, no mipmap filter.
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (gl.bind_texture)(GL_TEXTURE_2D, 0);
        }
        if let Err(e) = self.gl_check("glEGLImageTargetTexture2DOES") {
            // SAFETY: made above, deleted once.
            unsafe { (gl.delete_textures)(1, &texture) };
            return Err(e);
        }
        Ok(texture)
    }

    /// Deletes a texture and destroys its image. Called with the context current.
    fn release_image(&self, image: EGLImage, texture: GLuint) {
        // SAFETY: both were made by this converter and are released once; no draw that reads
        // them is pending past the frame that used them (CUDA waits for it when mapping).
        unsafe {
            (self.gl().delete_textures)(1, &texture);
            (self.display.libs.destroy_image)(self.display.dpy, image);
        }
    }

    /// Releases the imported buffers. Called with the context current.
    pub(crate) fn forget_images(&mut self) {
        for (_, image, texture) in std::mem::take(&mut self.images) {
            self.release_image(image, texture);
        }
    }

    /// Imports a DMA-BUF picture (once per buffer) and writes it, converted and scaled, into
    /// the output texture. Called with the context current; the work is queued, CUDA waits for
    /// it when it maps the texture.
    /// An error means the driver did not import or sample this buffer layout.
    pub(crate) fn convert(&mut self, frame: &DmaBufFrame) -> Result<(), String> {
        let texture = self.imported(frame)?;
        self.draw(texture, frame.width, frame.height)
    }

    /// Runs the program from `texture` (`width` x `height`) into the output texture.
    fn draw(&self, texture: GLuint, width: u32, height: u32) -> Result<(), String> {
        let gl = self.gl();
        let (tex_w, tex_h) = self.layout.texture_size(self.width, self.height);
        // SAFETY: a context is current; every object was made by this converter.
        unsafe {
            (gl.use_program)(self.program);
            (gl.uniform_2i)(self.src_size, width as GLint, height as GLint);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.framebuffer);
            (gl.viewport)(0, 0, tex_w as GLsizei, tex_h as GLsizei);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, texture);
            (gl.draw_arrays)(GL_TRIANGLES, 0, 3);
            (gl.bind_texture)(GL_TEXTURE_2D, 0);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.use_program)(0);
        }
        self.gl_check("drawing the picture")
    }

    /// Converts BGRX rows from memory (uploaded into a texture) as `convert` converts a
    /// DMA-BUF, for tests on a real driver without DMA-BUF import. With `through_image`, the
    /// texture is sampled through an EGLImage made of it, as imported buffers are.
    #[cfg(test)]
    pub(crate) fn convert_pixels(
        &mut self,
        bgrx: &[u8],
        width: u32,
        height: u32,
        through_image: bool,
    ) -> Result<(), String> {
        let gl = self.gl();
        let rgba: Vec<u8> = bgrx
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0], 255])
            .collect();
        let mut source = 0;
        // SAFETY: a context is current; the pixels hold width x height RGBA texels.
        unsafe {
            (gl.gen_textures)(1, &mut source);
            (gl.bind_texture)(GL_TEXTURE_2D, source);
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA8 as GLint,
                width as GLsizei,
                height as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                rgba.as_ptr().cast(),
            );
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (gl.bind_texture)(GL_TEXTURE_2D, 0);
        }
        self.gl_check("uploading the test picture")?;
        let result = if through_image {
            let libs = Arc::clone(&self.display.libs);
            let attribs = [EGL_NONE as EGLAttrib];
            // SAFETY: an image of a live texture of this (current) context.
            let image = unsafe {
                (libs.create_image)(
                    self.display.dpy,
                    self.context,
                    EGL_GL_TEXTURE_2D,
                    source as usize as *mut c_void,
                    attribs.as_ptr(),
                )
            };
            if image.is_null() {
                Err(format!(
                    "eglCreateImage(GL texture) failed ({})",
                    libs.error()
                ))
            } else {
                let drawn = self.bind_image(image).and_then(|t| {
                    let r = self.draw(t, width, height);
                    // SAFETY: made by bind_image, deleted once.
                    unsafe { (gl.delete_textures)(1, &t) };
                    r
                });
                // SAFETY: made above, destroyed once.
                unsafe { (libs.destroy_image)(self.display.dpy, image) };
                drawn
            }
        } else {
            self.draw(source, width, height)
        };
        // SAFETY: made above, deleted once.
        unsafe { (gl.delete_textures)(1, &source) };
        result
    }

    /// The output texture's bytes, read back through its framebuffer (tests).
    #[cfg(test)]
    pub(crate) fn read_output(&self) -> Vec<u8> {
        let gl = self.gl();
        let (w, h) = self.layout.texture_size(self.width, self.height);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        // SAFETY: a context is current; the buffer holds w x h RGBA pixels.
        unsafe {
            (gl.finish)();
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, self.framebuffer);
            (gl.read_pixels)(
                0,
                0,
                w as GLsizei,
                h as GLsizei,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                rgba.as_mut_ptr().cast(),
            );
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
        }
        rgba.as_chunks::<4>().0.iter().map(|p| p[0]).collect()
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        let current = self.current();
        let gl = &self.display.libs.gl;
        // SAFETY: each object was made by this context and is released once, with the context
        // current when that worked (otherwise the context's destruction frees them).
        unsafe {
            if current.is_ok() {
                for (_, _, texture) in &self.images {
                    (gl.delete_textures)(1, texture);
                }
                if self.framebuffer != 0 {
                    (gl.delete_framebuffers)(1, &self.framebuffer);
                }
                if self.output != 0 {
                    (gl.delete_textures)(1, &self.output);
                }
                if self.program != 0 {
                    (gl.delete_program)(self.program);
                }
            }
            drop(current);
            for (_, image, _) in self.images.drain(..) {
                (self.display.libs.destroy_image)(self.display.dpy, image);
            }
            (self.display.libs.destroy_context)(self.display.dpy, self.context);
        }
    }
}

#[cfg(test)]
mod tests {
    //! The real EGL and GL half on whatever driver the machine has: Mesa's software renderer
    //! (llvmpipe) in the build container, which has no DMA-BUF import. The conversion shader
    //! runs there from a texture uploaded from memory and through an EGLImage of that texture,
    //! and its output is compared with the CPU converter's.

    use super::*;
    use crate::linux::gpu;
    use crate::pixel::PixelBuffer;

    /// A display of the first EGL device a real driver offers, or why there is none.
    fn real_display() -> Result<Arc<EglDisplay>, String> {
        let libs = EglLibs::load(&EglLibNames::host())?;
        let devices = libs.devices()?;
        let first = devices.first().ok_or("no EGL device")?;
        EglDisplay::open_any(&libs, first)
    }

    fn picture(width: usize, height: usize) -> PixelBuffer {
        let mut bytes = vec![0u8; width * height * 4];
        for (i, p) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % width, i / width);
            // Gradients, saturated corners and every value of each channel somewhere.
            p[0] = (x * 255 / width.max(2).saturating_sub(1)) as u8;
            p[1] = (y * 255 / height.max(2).saturating_sub(1)) as u8;
            p[2] = ((x * 7 + y * 13) % 256) as u8;
            p[3] = 0;
        }
        PixelBuffer::from_bgrx(width, height, width * 4, Arc::new(bytes))
    }

    fn cpu_nv12(frame: &PixelBuffer, w: usize, h: usize, full: bool) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 3 / 2];
        let (luma, chroma) = out.split_at_mut(w * h);
        gpu::bgrx_to_nv12(frame, w, h, w, h, luma, w, chroma, w, full).unwrap();
        out
    }

    fn cpu_444(frame: &PixelBuffer, w: usize, h: usize, full: bool) -> Vec<u8> {
        let mut out = vec![0u8; w * 2 * h * 3];
        gpu::bgrx_to_yuv444_10(frame, w, h, w, h, &mut out, w * 2, h, full).unwrap();
        out
    }

    #[test]
    fn the_shader_converts_as_the_cpu_does_on_a_real_driver() {
        let display = match real_display() {
            Ok(d) => d,
            Err(why) => {
                eprintln!("skipped: no real EGL here ({why})");
                return;
            }
        };
        // Same size, a downscale (the size ladder) and an upscale with odd source sizes.
        for (src, dst) in [
            ((64, 48), (64, 48)),
            ((200, 120), (96, 54)),
            ((37, 21), (64, 36)),
        ] {
            let frame = picture(src.0, src.1);
            for full in [false, true] {
                for through_image in [false, true] {
                    let what = format!("{src:?} -> {dst:?}, full {full}, image {through_image}");
                    let (w, h) = dst;
                    let mut nv12 =
                        Converter::new(&display, OutputLayout::Nv12, w as u32, h as u32, full)
                            .unwrap();
                    let current = nv12.current().unwrap();
                    nv12.convert_pixels(frame.bytes(), src.0 as u32, src.1 as u32, through_image)
                        .unwrap();
                    let got = nv12.read_output();
                    drop(current);
                    let want = cpu_nv12(&frame, w, h, full);
                    let differ = got.iter().zip(&want).filter(|(a, b)| a != b).count();
                    assert_eq!(differ, 0, "{what}: NV12 bytes differ from the CPU's");
                    drop(nv12);

                    let mut yuv444 =
                        Converter::new(&display, OutputLayout::Yuv444P10, w as u32, h as u32, full)
                            .unwrap();
                    let current = yuv444.current().unwrap();
                    yuv444
                        .convert_pixels(frame.bytes(), src.0 as u32, src.1 as u32, through_image)
                        .unwrap();
                    let got = yuv444.read_output();
                    drop(current);
                    let want = cpu_444(&frame, w, h, full);
                    let sample = |b: &[u8], i: usize| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]);
                    let mut off_by_one = 0;
                    for i in 0..want.len() / 2 {
                        let (g, c) = (sample(&got, i), sample(&want, i));
                        assert_eq!(g & 0x3f, 0, "{what}: low bits set");
                        let step = (i32::from(g >> 6) - i32::from(c >> 6)).abs();
                        assert!(step <= 1, "{what}: sample {i} is {} not {}", g >> 6, c >> 6);
                        off_by_one += usize::from(step == 1);
                    }
                    assert!(
                        off_by_one * 1000 < want.len() / 2,
                        "{what}: {off_by_one} samples off by one"
                    );
                    drop(yuv444);
                }
            }
        }
    }
}
