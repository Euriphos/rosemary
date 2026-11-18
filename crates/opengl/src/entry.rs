//! Entry points whose arguments or effects need changing on the way to the
//! driver.

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(target_os = "macos")]
use static_init::dynamic;

use crate::driver::Entry;

#[cfg(target_os = "macos")]
fn enable_mipmap_perf_hack() -> bool {
    #[dynamic]
    static ENABLED: bool = std::env::var("ROSEMARY_GL_MIPMAP_PERF_HACK").as_deref() == Ok("1");
    *ENABLED
}

/// This crate's own `libGL` function `name`, where it has one.
pub fn address(name: &str) -> Option<u64> {
    let f = match name {
        "glDrawElements" => draw_elements as *const (),
        "glBindTexture" => bind_texture as *const (),
        "glDeleteTextures" => delete_textures as *const (),
        "glTexImage2D" => tex_image_2d as *const (),
        "glTexSubImage2D" => tex_sub_image_2d as *const (),
        "glCopyTexImage2D" => copy_tex_image_2d as *const (),
        "glCopyTexSubImage2D" => copy_tex_sub_image_2d as *const (),
        "glBindFramebuffer" | "glBindFramebufferEXT" => bind_framebuffer as *const (),
        "glDeleteFramebuffers" | "glDeleteFramebuffersEXT" => delete_framebuffers as *const (),
        "glFramebufferTexture" | "glFramebufferTextureEXT" => framebuffer_texture as *const (),
        "glFramebufferTexture1D" | "glFramebufferTexture1DEXT" => {
            framebuffer_texture_1d as *const ()
        }
        "glFramebufferTexture2D" | "glFramebufferTexture2DEXT" => {
            framebuffer_texture_2d as *const ()
        }
        "glFramebufferTexture3D" | "glFramebufferTexture3DEXT" => {
            framebuffer_texture_3d as *const ()
        }
        "glFramebufferTextureLayer" | "glFramebufferTextureLayerEXT" => {
            framebuffer_texture_layer as *const ()
        }
        "glFramebufferTextureFaceEXT" => framebuffer_texture_face as *const (),
        "glFramebufferRenderbuffer" | "glFramebufferRenderbufferEXT" => {
            framebuffer_renderbuffer as *const ()
        }
        "glBindVertexArrayAPPLE" => bind_vertex_array as *const (),
        "glGenVertexArraysAPPLE" => gen_vertex_arrays as *const (),
        "glDeleteVertexArraysAPPLE" => delete_vertex_arrays as *const (),
        "glFlush" => flush as *const (),
        "glFinish" => finish as *const (),
        "glFenceSync" => fence_sync as *const (),
        "glShaderSource" => crate::glsl::shader_source as *const (),
        // SDL's GL on a macOS host is Apple's; see [`crate::mipmap`].
        #[cfg(target_os = "macos")]
        "glGenerateMipmap" if apple_gl().is_some() && enable_mipmap_perf_hack() => {
            generate_mipmap as *const ()
        }
        _ => return draw_writer_address(name).or_else(|| crate::profile::address(name)),
    };
    Some(f as usize as u64)
}

const ELEMENT_ARRAY_BUFFER_BINDING: u32 = 0x8895;
const VERTEX_ARRAY_BINDING: u32 = 0x85B5;

/// Offsets below this are never a client array's address.
const LOWEST_CLIENT_POINTER: usize = 0x1_0000;

// SAFETY: each prototype is the one `<OpenGL/gl.h>` gives the name.
static DRAW_ELEMENTS: Entry<unsafe extern "C" fn(u32, i32, u32, *const c_void)> =
    unsafe { Entry::new(c"glDrawElements") };
static GET_INTEGERV: Entry<unsafe extern "C" fn(u32, *mut i32)> =
    unsafe { Entry::new(c"glGetIntegerv") };
static BIND_TEXTURE: Entry<unsafe extern "C" fn(u32, u32)> =
    unsafe { Entry::new(c"glBindTexture") };
static DELETE_TEXTURES: Entry<unsafe extern "C" fn(i32, *const u32)> =
    unsafe { Entry::new(c"glDeleteTextures") };
static TEX_IMAGE_2D: Entry<
    unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
> = unsafe { Entry::new(c"glTexImage2D") };
static TEX_SUB_IMAGE_2D: Entry<
    unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
> = unsafe { Entry::new(c"glTexSubImage2D") };
static COPY_TEX_IMAGE_2D: Entry<unsafe extern "C" fn(u32, i32, u32, i32, i32, i32, i32, i32)> =
    unsafe { Entry::new(c"glCopyTexImage2D") };
static COPY_TEX_SUB_IMAGE_2D: Entry<unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, i32, i32)> =
    unsafe { Entry::new(c"glCopyTexSubImage2D") };
static FLUSH: Entry<unsafe extern "C" fn()> = unsafe { Entry::new(c"glFlush") };
static FINISH: Entry<unsafe extern "C" fn()> = unsafe { Entry::new(c"glFinish") };
static FENCE_SYNC: Entry<unsafe extern "C" fn(u32, u32) -> *mut c_void> =
    unsafe { Entry::new(c"glFenceSync") };

/// Keep a malformed indexed draw from taking the host driver down with it.
///
/// Apple's GL treats `indices` as an offset whenever an element array buffer
/// is bound; Mesa dereferences a small offset as a client pointer when none is.
/// The diagnostic names the lost state instead of leaving a driver crash with
/// no GL error.
unsafe extern "C" fn draw_elements(mode: u32, count: i32, kind: u32, indices: *const c_void) {
    let (Some(draw), Some(get)) = (DRAW_ELEMENTS.get(), GET_INTEGERV.get()) else {
        return;
    };
    let (mut element, mut vao) = (0, 0);
    // SAFETY: writable ints, one value each.
    unsafe {
        get(ELEMENT_ARRAY_BUFFER_BINDING, &mut element);
        get(VERTEX_ARRAY_BINDING, &mut vao);
    }
    if element == 0 && (indices as usize) < LOWEST_CLIENT_POINTER {
        eprintln!(
            "rosemary: OpenGL: glDrawElements has VAO {vao}, no element-array buffer, and \
             offset {:#x}; draw skipped",
            indices as usize
        );
        return;
    }
    appkit::opengl::iosurface_framebuffer_drawn();
    // SAFETY: the guest's call, passed on.
    unsafe { draw(mode, count, kind, indices) };
}

unsafe extern "C" fn bind_texture(target: u32, texture: u32) {
    let Some(real) = BIND_TEXTURE.get() else {
        return;
    };
    // SAFETY: the guest's call, passed on.
    unsafe { real(target, texture) };
    appkit::opengl::iosurface_texture_bound(target, texture);
}

unsafe extern "C" fn delete_textures(count: i32, textures: *const u32) {
    let Some(real) = DELETE_TEXTURES.get() else {
        return;
    };
    // SAFETY: the guest's call, passed on.
    unsafe { real(count, textures) };
    // SAFETY: the same readable texture-name array the driver just consumed.
    unsafe { appkit::opengl::iosurface_textures_deleted(count, textures) };
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn tex_image_2d(
    target: u32,
    level: i32,
    internal_format: i32,
    width: i32,
    height: i32,
    border: i32,
    format: u32,
    kind: u32,
    pixels: *const c_void,
) {
    let Some(real) = TEX_IMAGE_2D.get() else {
        return;
    };
    // SAFETY: the guest's call, passed on.
    unsafe {
        real(
            target,
            level,
            internal_format,
            width,
            height,
            border,
            format,
            kind,
            pixels,
        )
    };
    if level == 0 {
        appkit::opengl::iosurface_texture_respecified(target);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn tex_sub_image_2d(
    target: u32,
    level: i32,
    xoffset: i32,
    yoffset: i32,
    width: i32,
    height: i32,
    format: u32,
    kind: u32,
    pixels: *const c_void,
) {
    let Some(real) = TEX_SUB_IMAGE_2D.get() else {
        return;
    };
    // SAFETY: the guest's call, passed on.
    unsafe {
        real(
            target, level, xoffset, yoffset, width, height, format, kind, pixels,
        )
    };
    if level == 0 {
        appkit::opengl::iosurface_texture_modified(target);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn copy_tex_image_2d(
    target: u32,
    level: i32,
    internal_format: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    border: i32,
) {
    let Some(real) = COPY_TEX_IMAGE_2D.get() else {
        return;
    };
    // SAFETY: the guest's call, passed on.
    unsafe { real(target, level, internal_format, x, y, width, height, border) };
    if level == 0 {
        appkit::opengl::iosurface_texture_respecified(target);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn copy_tex_sub_image_2d(
    target: u32,
    level: i32,
    xoffset: i32,
    yoffset: i32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) {
    let Some(real) = COPY_TEX_SUB_IMAGE_2D.get() else {
        return;
    };
    // SAFETY: the guest's call, passed on.
    unsafe { real(target, level, xoffset, yoffset, x, y, width, height) };
    if level == 0 {
        appkit::opengl::iosurface_texture_modified(target);
    }
}

/// Core and `EXT` framebuffer functions share identical dispatch slots in
/// Apple's `libGL.dylib`; probe the core spelling first and fall back to `EXT`.
fn fbo_entry(core: &CStr, ext: &CStr) -> Option<*mut c_void> {
    sdl3::video::gl_proc_address(core).or_else(|| sdl3::video::gl_proc_address(ext))
}

unsafe extern "C" fn bind_framebuffer(target: u32, framebuffer: u32) {
    let Some(entry) = fbo_entry(c"glBindFramebuffer", c"glBindFramebufferEXT") else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLuint)`.
    let real: unsafe extern "C" fn(u32, u32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, framebuffer) };
    appkit::opengl::iosurface_framebuffer_bound(target, framebuffer);
}

unsafe extern "C" fn delete_framebuffers(count: i32, framebuffers: *const u32) {
    let Some(entry) = fbo_entry(c"glDeleteFramebuffers", c"glDeleteFramebuffersEXT") else {
        return;
    };
    // SAFETY: both spellings are `void (GLsizei, const GLuint *)`.
    let real: unsafe extern "C" fn(i32, *const u32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(count, framebuffers) };
    // SAFETY: the same readable framebuffer-name array the driver just consumed.
    unsafe { appkit::opengl::iosurface_framebuffers_deleted(count, framebuffers) };
}

unsafe extern "C" fn framebuffer_texture(target: u32, attachment: u32, texture: u32, level: i32) {
    let Some(entry) = fbo_entry(c"glFramebufferTexture", c"glFramebufferTextureEXT") else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLenum, GLuint, GLint)`.
    let real: unsafe extern "C" fn(u32, u32, u32, i32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, texture, level) };
    appkit::opengl::iosurface_framebuffer_texture(target, attachment, texture, level);
}

unsafe extern "C" fn framebuffer_texture_1d(
    target: u32,
    attachment: u32,
    textarget: u32,
    texture: u32,
    level: i32,
) {
    let Some(entry) = fbo_entry(c"glFramebufferTexture1D", c"glFramebufferTexture1DEXT") else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLenum, GLenum, GLuint, GLint)`.
    let real: unsafe extern "C" fn(u32, u32, u32, u32, i32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, textarget, texture, level) };
    appkit::opengl::iosurface_framebuffer_attachment_replaced(target, attachment);
}

unsafe extern "C" fn framebuffer_texture_2d(
    target: u32,
    attachment: u32,
    textarget: u32,
    texture: u32,
    level: i32,
) {
    let Some(entry) = fbo_entry(c"glFramebufferTexture2D", c"glFramebufferTexture2DEXT") else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLenum, GLenum, GLuint, GLint)`.
    let real: unsafe extern "C" fn(u32, u32, u32, u32, i32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, textarget, texture, level) };
    appkit::opengl::iosurface_framebuffer_texture_2d(target, attachment, textarget, texture, level);
}

unsafe extern "C" fn framebuffer_texture_3d(
    target: u32,
    attachment: u32,
    textarget: u32,
    texture: u32,
    level: i32,
    zoffset: i32,
) {
    let Some(entry) = fbo_entry(c"glFramebufferTexture3D", c"glFramebufferTexture3DEXT") else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLenum, GLenum, GLuint, GLint, GLint)`.
    let real: unsafe extern "C" fn(u32, u32, u32, u32, i32, i32) =
        unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, textarget, texture, level, zoffset) };
    appkit::opengl::iosurface_framebuffer_attachment_replaced(target, attachment);
}

unsafe extern "C" fn framebuffer_texture_layer(
    target: u32,
    attachment: u32,
    texture: u32,
    level: i32,
    layer: i32,
) {
    let Some(entry) = fbo_entry(
        c"glFramebufferTextureLayer",
        c"glFramebufferTextureLayerEXT",
    ) else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLenum, GLuint, GLint, GLint)`.
    let real: unsafe extern "C" fn(u32, u32, u32, i32, i32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, texture, level, layer) };
    appkit::opengl::iosurface_framebuffer_attachment_replaced(target, attachment);
}

unsafe extern "C" fn framebuffer_texture_face(
    target: u32,
    attachment: u32,
    texture: u32,
    level: i32,
    face: u32,
) {
    let Some(entry) = sdl3::video::gl_proc_address(c"glFramebufferTextureFaceEXT") else {
        return;
    };
    // SAFETY: `glFramebufferTextureFaceEXT` is `void (GLenum, GLenum, GLuint, GLint, GLenum)`.
    let real: unsafe extern "C" fn(u32, u32, u32, i32, u32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, texture, level, face) };
    appkit::opengl::iosurface_framebuffer_attachment_replaced(target, attachment);
}

unsafe extern "C" fn framebuffer_renderbuffer(
    target: u32,
    attachment: u32,
    renderbuffertarget: u32,
    renderbuffer: u32,
) {
    let Some(entry) = fbo_entry(
        c"glFramebufferRenderbuffer",
        c"glFramebufferRenderbufferEXT",
    ) else {
        return;
    };
    // SAFETY: both spellings are `void (GLenum, GLenum, GLenum, GLuint)`.
    let real: unsafe extern "C" fn(u32, u32, u32, u32) = unsafe { std::mem::transmute(entry) };
    unsafe { real(target, attachment, renderbuffertarget, renderbuffer) };
    appkit::opengl::iosurface_framebuffer_attachment_replaced(target, attachment);
}

/// The driver's spelling of a vertex array function: Apple's legacy contexts
/// have the APPLE extension, other drivers the core or ARB functions.
fn vao_entry(core: &CStr, apple: &CStr) -> Option<*mut c_void> {
    let core_supported = sdl3::video::gl_current_version().is_some()
        || sdl3::video::gl_extension_supported(c"GL_ARB_vertex_array_object");
    let name = if core_supported {
        core
    } else if sdl3::video::gl_extension_supported(c"GL_APPLE_vertex_array_object") {
        apple
    } else {
        return None;
    };
    sdl3::video::gl_proc_address(name)
}

unsafe extern "C" fn bind_vertex_array(array: u32) {
    if let Some(entry) = vao_entry(c"glBindVertexArray", c"glBindVertexArrayAPPLE") {
        // SAFETY: both spellings are `void (GLuint)`.
        let f: unsafe extern "C" fn(u32) = unsafe { std::mem::transmute(entry) };
        unsafe { f(array) };
    }
}

unsafe extern "C" fn gen_vertex_arrays(count: i32, arrays: *mut u32) {
    if let Some(entry) = vao_entry(c"glGenVertexArrays", c"glGenVertexArraysAPPLE") {
        // SAFETY: both spellings are `void (GLsizei, GLuint *)`.
        let f: unsafe extern "C" fn(i32, *mut u32) = unsafe { std::mem::transmute(entry) };
        unsafe { f(count, arrays) };
    }
}

unsafe extern "C" fn delete_vertex_arrays(count: i32, arrays: *const u32) {
    if let Some(entry) = vao_entry(c"glDeleteVertexArrays", c"glDeleteVertexArraysAPPLE") {
        // SAFETY: both spellings are `void (GLsizei, const GLuint *)`.
        let f: unsafe extern "C" fn(i32, *const u32) = unsafe { std::mem::transmute(entry) };
        unsafe { f(count, arrays) };
    }
}

#[cfg(target_os = "macos")]
fn apple_gl() -> Option<&'static crate::mipmap::Gl> {
    static GL: std::sync::OnceLock<Option<crate::mipmap::Gl>> = std::sync::OnceLock::new();
    GL.get_or_init(|| {
        crate::mipmap::Gl::load(|name| {
            crate::driver::address(name.to_str().ok()?).map(|address| address as usize)
        })
    })
    .as_ref()
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn generate_mipmap(target: u32) {
    if let Some(gl) = apple_gl() {
        // SAFETY: the guest's call, made with its context current.
        unsafe { gl.generate_mipmap(target) };
    }
}

/// A single-buffered Mac context presents on a flush; see
/// `appkit::opengl::present_single_buffered`.
unsafe extern "C" fn flush() {
    if let Some(real) = FLUSH.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real() };
    }
    appkit::opengl::iosurface_textures_flushed();
    appkit::opengl::present_single_buffered();
}

unsafe extern "C" fn finish() {
    if let Some(real) = FINISH.get() {
        // SAFETY: the guest's call, passed on.
        unsafe { real() };
    }
    appkit::opengl::iosurface_textures_synced();
    appkit::opengl::present_single_buffered();
}

unsafe extern "C" fn fence_sync(condition: u32, flags: u32) -> *mut c_void {
    let sync = match FENCE_SYNC.get() {
        // SAFETY: `glFenceSync` is `GLsync (GLenum, GLbitfield)` in `libGL.dylib`.
        Some(real) => unsafe { real(condition, flags) },
        None => std::ptr::null_mut(),
    };
    appkit::opengl::iosurface_textures_synced();
    sync
}

struct DrawSpec {
    slot: AtomicUsize,
    primary: &'static CStr,
    fallback: Option<&'static CStr>,
}

impl DrawSpec {
    fn resolve(&self) -> Option<u64> {
        let cached = self.slot.load(Ordering::Acquire);
        if cached != 0 {
            return Some(cached as u64);
        }
        let resolved = self
            .primary
            .to_str()
            .ok()
            .and_then(crate::driver::address)
            .or_else(|| {
                self.fallback
                    .and_then(|name| name.to_str().ok())
                    .and_then(crate::driver::address)
            })?;
        self.slot.store(resolved as usize, Ordering::Release);
        Some(resolved)
    }
}

unsafe extern "C" fn resolve_draw_target(spec: *const DrawSpec) -> *const c_void {
    appkit::opengl::iosurface_framebuffer_drawn();
    let spec = unsafe { &*spec };
    spec.resolve().unwrap_or(0) as usize as *const c_void
}

macro_rules! draw_writers {
    ($( $fn_name:ident => $primary:literal $( / $fallback:literal )? ),* $(,)?) => {
        $(
            mod $fn_name {
                use super::*;

                static SPEC: DrawSpec = DrawSpec {
                    slot: AtomicUsize::new(0),
                    primary: $primary,
                    fallback: draw_writers!(@fallback $( $fallback )?),
                };

                #[cfg(target_arch = "x86_64")]
                #[unsafe(naked)]
                pub(super) unsafe extern "C" fn entry() {
                    core::arch::naked_asm!(
                        "push    rbp",
                        "mov     rbp, rsp",
                        "sub     rsp, 192",
                        "movaps  [rsp + 0], xmm0",
                        "movaps  [rsp + 16], xmm1",
                        "movaps  [rsp + 32], xmm2",
                        "movaps  [rsp + 48], xmm3",
                        "movaps  [rsp + 64], xmm4",
                        "movaps  [rsp + 80], xmm5",
                        "movaps  [rsp + 96], xmm6",
                        "movaps  [rsp + 112], xmm7",
                        "mov     [rsp + 128], rdi",
                        "mov     [rsp + 136], rsi",
                        "mov     [rsp + 144], rdx",
                        "mov     [rsp + 152], rcx",
                        "mov     [rsp + 160], r8",
                        "mov     [rsp + 168], r9",
                        "mov     [rsp + 176], rax",
                        "lea     rdi, [rip + {spec}]",
                        "call    {resolve}",
                        "mov     r11, rax",
                        "movaps  xmm0, [rsp + 0]",
                        "movaps  xmm1, [rsp + 16]",
                        "movaps  xmm2, [rsp + 32]",
                        "movaps  xmm3, [rsp + 48]",
                        "movaps  xmm4, [rsp + 64]",
                        "movaps  xmm5, [rsp + 80]",
                        "movaps  xmm6, [rsp + 96]",
                        "movaps  xmm7, [rsp + 112]",
                        "mov     rdi, [rsp + 128]",
                        "mov     rsi, [rsp + 136]",
                        "mov     rdx, [rsp + 144]",
                        "mov     rcx, [rsp + 152]",
                        "mov     r8,  [rsp + 160]",
                        "mov     r9,  [rsp + 168]",
                        "mov     rax, [rsp + 176]",
                        "add     rsp, 192",
                        "pop     rbp",
                        "jmp     r11",
                        spec = sym SPEC,
                        resolve = sym resolve_draw_target,
                    )
                }

                #[cfg(target_arch = "aarch64")]
                #[unsafe(naked)]
                pub(super) unsafe extern "C" fn entry() {
                    core::arch::naked_asm!(
                        "stp     x29, x30, [sp, #-16]!",
                        "mov     x29, sp",
                        "sub     sp, sp, #208",
                        "stp     q0, q1, [sp, #0]",
                        "stp     q2, q3, [sp, #32]",
                        "stp     q4, q5, [sp, #64]",
                        "stp     q6, q7, [sp, #96]",
                        "stp     x0, x1, [sp, #128]",
                        "stp     x2, x3, [sp, #144]",
                        "stp     x4, x5, [sp, #160]",
                        "stp     x6, x7, [sp, #176]",
                        "str     x8,      [sp, #192]",
                        "adrp    x0, {spec}",
                        "add     x0, x0, :lo12:{spec}",
                        "bl      {resolve}",
                        "mov     x9, x0",
                        "ldp     q0, q1, [sp, #0]",
                        "ldp     q2, q3, [sp, #32]",
                        "ldp     q4, q5, [sp, #64]",
                        "ldp     q6, q7, [sp, #96]",
                        "ldp     x0, x1, [sp, #128]",
                        "ldp     x2, x3, [sp, #144]",
                        "ldp     x4, x5, [sp, #160]",
                        "ldp     x6, x7, [sp, #176]",
                        "ldr     x8,      [sp, #192]",
                        "add     sp, sp, #208",
                        "ldp     x29, x30, [sp], #16",
                        "br      x9",
                        spec = sym SPEC,
                        resolve = sym resolve_draw_target,
                    )
                }

                pub(super) fn address() -> Option<u64> {
                    SPEC.resolve()?;
                    Some(entry as *const () as usize as u64)
                }
            }
        )*

        fn draw_writer_address(name: &str) -> Option<u64> {
            match name {
                $(
                    _ if name == $primary.to_str().unwrap() => $fn_name::address(),
                )*
                _ => None,
            }
        }
    };
    (@fallback $fallback:literal) => {
        Some($fallback)
    };
    (@fallback) => {
        None
    };
}

draw_writers! {
    gl_begin => c"glBegin",
    gl_bitmap => c"glBitmap",
    gl_blit_framebuffer => c"glBlitFramebuffer" / c"glBlitFramebufferEXT",
    gl_blit_framebuffer_ext => c"glBlitFramebufferEXT" / c"glBlitFramebuffer",
    gl_call_list => c"glCallList",
    gl_call_lists => c"glCallLists",
    gl_clear => c"glClear",
    gl_clear_bufferfi => c"glClearBufferfi",
    gl_clear_bufferfv => c"glClearBufferfv",
    gl_clear_bufferiv => c"glClearBufferiv",
    gl_clear_bufferuiv => c"glClearBufferuiv",
    gl_draw_arrays => c"glDrawArrays",
    gl_draw_arrays_indirect => c"glDrawArraysIndirect",
    gl_draw_arrays_instanced => c"glDrawArraysInstanced" / c"glDrawArraysInstancedARB",
    gl_draw_arrays_instanced_arb => c"glDrawArraysInstancedARB" / c"glDrawArraysInstanced",
    gl_draw_element_array_apple => c"glDrawElementArrayAPPLE",
    gl_draw_elements_base_vertex => c"glDrawElementsBaseVertex",
    gl_draw_elements_indirect => c"glDrawElementsIndirect",
    gl_draw_elements_instanced => c"glDrawElementsInstanced" / c"glDrawElementsInstancedARB",
    gl_draw_elements_instanced_arb => c"glDrawElementsInstancedARB" / c"glDrawElementsInstanced",
    gl_draw_elements_instanced_base_vertex => c"glDrawElementsInstancedBaseVertex",
    gl_draw_pixels => c"glDrawPixels",
    gl_draw_range_element_array_apple => c"glDrawRangeElementArrayAPPLE",
    gl_draw_range_elements => c"glDrawRangeElements" / c"glDrawRangeElementsEXT",
    gl_draw_range_elements_base_vertex => c"glDrawRangeElementsBaseVertex",
    gl_draw_range_elements_ext => c"glDrawRangeElementsEXT" / c"glDrawRangeElements",
    gl_draw_transform_feedback => c"glDrawTransformFeedback",
    gl_draw_transform_feedback_stream => c"glDrawTransformFeedbackStream",
    gl_eval_mesh1 => c"glEvalMesh1",
    gl_eval_mesh2 => c"glEvalMesh2",
    gl_eval_point1 => c"glEvalPoint1",
    gl_eval_point2 => c"glEvalPoint2",
    gl_multi_draw_arrays => c"glMultiDrawArrays" / c"glMultiDrawArraysEXT",
    gl_multi_draw_arrays_ext => c"glMultiDrawArraysEXT" / c"glMultiDrawArrays",
    gl_multi_draw_element_array_apple => c"glMultiDrawElementArrayAPPLE",
    gl_multi_draw_elements => c"glMultiDrawElements" / c"glMultiDrawElementsEXT",
    gl_multi_draw_elements_base_vertex => c"glMultiDrawElementsBaseVertex",
    gl_multi_draw_elements_ext => c"glMultiDrawElementsEXT" / c"glMultiDrawElements",
    gl_multi_draw_elements_indirect_apple => c"glMultiDrawElementsIndirectAPPLE",
    gl_multi_draw_elements_indirect_base_instance_apple => c"glMultiDrawElementsIndirectBaseInstanceAPPLE",
    gl_multi_draw_range_element_array_apple => c"glMultiDrawRangeElementArrayAPPLE",
    gl_rectd => c"glRectd",
    gl_rectdv => c"glRectdv",
    gl_rectf => c"glRectf",
    gl_rectfv => c"glRectfv",
    gl_recti => c"glRecti",
    gl_rectiv => c"glRectiv",
    gl_rects => c"glRects",
    gl_rectsv => c"glRectsv",
}
