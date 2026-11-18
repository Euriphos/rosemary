//! Live CGL texture bindings backed by IOSurface memory.
//!
//! Apple's binding is not a one-time texture upload.  A producer flushes, a
//! consumer rebinds, and the same IOSurface storage becomes visible across GL
//! contexts.  Host GL cannot import this runtime's ordinary IOSurface memory,
//! so those documented synchronization boundaries copy between the texture
//! and the retained surface while preserving that observable contract.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

use corefoundation::base::CFTypeRef;

use super::{CGLContextObj, CURRENT, handle_in, share_root};

const K_CGL_NO_ERROR: i32 = 0;
const K_CGL_BAD_CONTEXT: i32 = 10004;
const K_CGL_BAD_VALUE: i32 = 10008;
const K_CGL_BAD_ENUMERATION: i32 = 10010;
const K_CGL_BAD_ADDRESS: i32 = 10014;

const GL_TEXTURE_RECTANGLE_ARB: u32 = 0x84F5;
const GL_TEXTURE_BINDING_RECTANGLE_ARB: u32 = 0x84F6;
const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const GL_FRAMEBUFFER: u32 = 0x8D40;

const GL_RED: u32 = 0x1903;
const GL_RG: u32 = 0x8227;
const GL_RGB: u32 = 0x1907;
const GL_RGBA: u32 = 0x1908;
const GL_BGRA: u32 = 0x80E1;
const GL_R8: u32 = 0x8229;
const GL_RG8: u32 = 0x822B;
const GL_RGB8: u32 = 0x8051;
const GL_RGBA8: u32 = 0x8058;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_HALF_APPLE: u32 = 0x140B;
const GL_UNSIGNED_INT_8_8_8_8_REV: u32 = 0x8367;
const GL_UNSIGNED_INT_2_10_10_10_REV: u32 = 0x8368;

const GL_PACK_ROW_LENGTH: u32 = 0x0D02;
const GL_PACK_SKIP_ROWS: u32 = 0x0D03;
const GL_PACK_SKIP_PIXELS: u32 = 0x0D04;
const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_UNPACK_ROW_LENGTH: u32 = 0x0CF2;
const GL_UNPACK_SKIP_ROWS: u32 = 0x0CF3;
const GL_UNPACK_SKIP_PIXELS: u32 = 0x0CF4;
const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;
const GL_PIXEL_PACK_BUFFER: u32 = 0x88EB;
const GL_PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
const GL_PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const GL_PIXEL_UNPACK_BUFFER_BINDING: u32 = 0x88EF;

type GetIntegerv = unsafe extern "C" fn(u32, *mut i32);
type BindTexture = unsafe extern "C" fn(u32, u32);
type BindBuffer = unsafe extern "C" fn(u32, u32);
type PixelStorei = unsafe extern "C" fn(u32, i32);
type TexImage2D = unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
type TexSubImage2D = unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
type GetTexImage = unsafe extern "C" fn(u32, i32, u32, u32, *mut c_void);

#[derive(Clone, Copy)]
struct Gl {
    get_integerv: GetIntegerv,
    bind_texture: BindTexture,
    bind_buffer: BindBuffer,
    pixel_store_i: PixelStorei,
    tex_image_2d: TexImage2D,
    tex_sub_image_2d: TexSubImage2D,
    get_tex_image: GetTexImage,
}

fn gl() -> Option<&'static Gl> {
    static GL: OnceLock<Gl> = OnceLock::new();
    if let Some(gl) = GL.get() {
        return Some(gl);
    }
    let address = |name| sdl3::video::gl_proc_address(name);
    // SAFETY: each entry is transmuted to the prototype from OpenGL's header.
    let loaded = unsafe {
        Gl {
            get_integerv: std::mem::transmute(address(c"glGetIntegerv")?),
            bind_texture: std::mem::transmute(address(c"glBindTexture")?),
            bind_buffer: std::mem::transmute(address(c"glBindBuffer")?),
            pixel_store_i: std::mem::transmute(address(c"glPixelStorei")?),
            tex_image_2d: std::mem::transmute(address(c"glTexImage2D")?),
            tex_sub_image_2d: std::mem::transmute(address(c"glTexSubImage2D")?),
            get_tex_image: std::mem::transmute(address(c"glGetTexImage")?),
        }
    };
    let _ = GL.set(loaded);
    GL.get()
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TextureKey {
    group: usize,
    target: u32,
    texture: u32,
}

struct Binding {
    surface: usize,
    plane: usize,
    width: i32,
    height: i32,
    internal_format: u32,
    format: u32,
    kind: u32,
    bytes_per_pixel: usize,
    revision: Mutex<iosurface::ContentRevision>,
}

impl Binding {
    fn visible_row_bytes(&self) -> Option<usize> {
        usize::try_from(self.width)
            .ok()?
            .checked_mul(self.bytes_per_pixel)
    }

    fn surface(&self) -> CFTypeRef {
        self.surface as CFTypeRef
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        // SAFETY: CGLTexImageIOSurface2D retained this surface for the live
        // texture binding.
        unsafe { corefoundation::api::CFRelease(self.surface()) };
    }
}

fn bindings() -> &'static Mutex<HashMap<TextureKey, Arc<Binding>>> {
    static BINDINGS: OnceLock<Mutex<HashMap<TextureKey, Arc<Binding>>>> = OnceLock::new();
    BINDINGS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Default)]
struct ContextFramebuffers {
    draw_fbo: u32,
    read_fbo: u32,
    /// `(fbo, attachment) -> TextureKey` for non-zero FBO attachments backed by
    /// `GL_TEXTURE_RECTANGLE_ARB` level 0.
    attachments: HashMap<(u32, u32), TextureKey>,
    /// Rectangle textures modified on this context since its last flush.
    dirty: HashSet<TextureKey>,
}

/// Tracks which `GL_TEXTURE_RECTANGLE_ARB` textures each context may have
/// modified through OpenGL since that context's last flush or sync fence.
///
/// Apple's OpenGL stops at 4.1 Core / 2.1 Legacy (no image load/store or
/// direct-state-access texture writes), so a rectangle IOSurface texture can
/// only be modified by GL when attached to an active draw framebuffer or
/// targeted by `glTexSubImage2D` / `glCopyTexSubImage2D`.  Sampled-only
/// textures (such as Chromium's CPU-rasterized tile and video plane IOSurfaces)
/// are never read back on `glFlush`, `glFinish`, or `glFenceSync`.
#[derive(Default)]
struct WriteTracker {
    contexts: HashMap<usize, ContextFramebuffers>,
}

impl WriteTracker {
    fn record_draw(&mut self, context: usize) {
        let Some(state) = self.contexts.get_mut(&context) else {
            return;
        };
        let draw_fbo = state.draw_fbo;
        if draw_fbo == 0 {
            return;
        }
        for (&(fbo, _), &key) in &state.attachments {
            if fbo == draw_fbo {
                state.dirty.insert(key);
            }
        }
    }

    fn bind_framebuffer(&mut self, context: usize, target: u32, framebuffer: u32) {
        let state = self.contexts.entry(context).or_default();
        match target {
            GL_FRAMEBUFFER => {
                state.draw_fbo = framebuffer;
                state.read_fbo = framebuffer;
            }
            GL_DRAW_FRAMEBUFFER => {
                state.draw_fbo = framebuffer;
            }
            GL_READ_FRAMEBUFFER => {
                state.read_fbo = framebuffer;
            }
            _ => {}
        }
    }

    fn delete_framebuffers(&mut self, context: usize, deleted: &[u32]) {
        let Some(state) = self.contexts.get_mut(&context) else {
            return;
        };
        for &fbo in deleted {
            if fbo == 0 {
                continue;
            }
            if state.draw_fbo == fbo {
                state.draw_fbo = 0;
            }
            if state.read_fbo == fbo {
                state.read_fbo = 0;
            }
        }
        state
            .attachments
            .retain(|&(fbo, _), _| fbo == 0 || !deleted.contains(&fbo));
    }

    fn set_framebuffer_attachment(
        &mut self,
        context: usize,
        group: usize,
        target: u32,
        attachment: u32,
        rectangle_texture: Option<u32>,
    ) {
        let state = self.contexts.entry(context).or_default();
        let fbo = match target {
            GL_FRAMEBUFFER | GL_DRAW_FRAMEBUFFER => state.draw_fbo,
            GL_READ_FRAMEBUFFER => state.read_fbo,
            _ => return,
        };
        if fbo == 0 {
            return;
        }
        state.attachments.remove(&(fbo, attachment));
        if let Some(texture) = rectangle_texture
            && texture != 0
        {
            let key = TextureKey {
                group,
                target: GL_TEXTURE_RECTANGLE_ARB,
                texture,
            };
            state.attachments.insert((fbo, attachment), key);
        }
    }

    fn mark_texture_dirty(&mut self, context: usize, key: TextureKey) {
        self.contexts.entry(context).or_default().dirty.insert(key);
    }

    fn take_key_if_dirty(&mut self, key: TextureKey) -> bool {
        let mut dirty = false;
        for state in self.contexts.values_mut() {
            if state.dirty.remove(&key) {
                dirty = true;
            }
        }
        dirty
    }

    fn on_surface_bound(&mut self, key: TextureKey) {
        for state in self.contexts.values_mut() {
            state.dirty.remove(&key);
        }
    }

    fn texture_respecified(&mut self, key: TextureKey) {
        for state in self.contexts.values_mut() {
            state.dirty.remove(&key);
            state.attachments.retain(|_, &mut attached| attached != key);
        }
    }

    fn textures_deleted(&mut self, group: usize, deleted: &[u32]) {
        for state in self.contexts.values_mut() {
            state
                .dirty
                .retain(|key| key.group != group || !deleted.contains(&key.texture));
            state
                .attachments
                .retain(|_, key| key.group != group || !deleted.contains(&key.texture));
        }
    }

    fn take_dirty_for_flush(&mut self, context: usize, group: usize) -> Vec<TextureKey> {
        let Some(state) = self.contexts.get_mut(&context) else {
            return Vec::new();
        };
        state.dirty.extract_if(|key| key.group == group).collect()
    }

    fn release_context(&mut self, context: usize) {
        self.contexts.remove(&context);
    }

    fn release_group(&mut self, group: usize) {
        for state in self.contexts.values_mut() {
            state.dirty.retain(|key| key.group != group);
            state.attachments.retain(|_, key| key.group != group);
        }
    }
}

fn write_tracker() -> &'static Mutex<WriteTracker> {
    static TRACKER: OnceLock<Mutex<WriteTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(WriteTracker::default()))
}

thread_local! {
    /// Non-zero when the current thread has issued at least one pixel-writing
    /// draw, clear, or blit command on that `CGLContext` since its last FBO or
    /// flush transition.  Avoids locking `write_tracker()` on every draw call.
    static PENDING_DRAW_CONTEXT: Cell<usize> = const { Cell::new(0) };
}

fn commit_pending_thread_draw_locked(tracker: &mut WriteTracker) {
    let pending = PENDING_DRAW_CONTEXT.replace(0);
    if pending != 0 {
        tracker.record_draw(pending);
    }
}

/// Flush any buffered per-thread draw flag into `WriteTracker` before the
/// thread changes or clears its current `CGLContext`.
pub fn flush_thread_draw_state() {
    let pending = PENDING_DRAW_CONTEXT.replace(0);
    if pending != 0 {
        write_tracker()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_draw(pending);
    }
}

/// Record that a pixel-writing draw, clear, or framebuffer blit command is
/// executing on the current context's `GL_DRAW_FRAMEBUFFER`.
pub fn framebuffer_drawn() {
    let current = CURRENT.get() as usize;
    if current == 0 {
        return;
    }
    let previous = PENDING_DRAW_CONTEXT.replace(current);
    if previous != 0 && previous != current {
        write_tracker()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_draw(previous);
    }
}

fn current_context_and_group() -> Option<(usize, usize)> {
    let receiver = CURRENT.get();
    (!receiver.is_null()).then(|| (receiver as usize, share_root(receiver) as usize))
}

fn current_group() -> Option<usize> {
    current_context_and_group().map(|(_, group)| group)
}

fn binding_for(group: usize, target: u32, texture: u32) -> Option<Arc<Binding>> {
    bindings()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&TextureKey {
            group,
            target,
            texture,
        })
        .cloned()
}

fn bytes_per_pixel(internal_format: u32, format: u32, kind: u32) -> Option<usize> {
    match (internal_format, format, kind) {
        (
            GL_RGB | GL_RGB8 | GL_RGBA | GL_RGBA8,
            GL_BGRA,
            GL_UNSIGNED_INT_8_8_8_8_REV | GL_UNSIGNED_INT_2_10_10_10_REV,
        ) => Some(4),
        (GL_RGBA | GL_RGBA8, GL_RGBA, GL_HALF_APPLE) => Some(8),
        (GL_RED | GL_R8, GL_RED, GL_UNSIGNED_BYTE) => Some(1),
        (GL_RG | GL_RG8, GL_RG, GL_UNSIGNED_BYTE) => Some(2),
        _ => None,
    }
}

fn plane_extent(surface: CFTypeRef, plane: usize) -> Option<(usize, usize)> {
    let count = unsafe { iosurface::IOSurfaceGetPlaneCount(surface) };
    if count == 0 {
        return (plane == 0).then(|| unsafe {
            (
                iosurface::IOSurfaceGetWidth(surface),
                iosurface::IOSurfaceGetHeight(surface),
            )
        });
    }
    (plane < count).then(|| unsafe {
        (
            iosurface::IOSurfaceGetWidthOfPlane(surface, plane),
            iosurface::IOSurfaceGetHeightOfPlane(surface, plane),
        )
    })
}

#[derive(Clone, Copy)]
struct PixelStore {
    alignment: i32,
    row_length: i32,
    skip_rows: i32,
    skip_pixels: i32,
    buffer: i32,
}

unsafe fn set_transfer_state(gl: &Gl, pack: bool) -> PixelStore {
    let (alignment_name, row_name, rows_name, pixels_name, binding_name, buffer_target) = match pack
    {
        true => (
            GL_PACK_ALIGNMENT,
            GL_PACK_ROW_LENGTH,
            GL_PACK_SKIP_ROWS,
            GL_PACK_SKIP_PIXELS,
            GL_PIXEL_PACK_BUFFER_BINDING,
            GL_PIXEL_PACK_BUFFER,
        ),
        false => (
            GL_UNPACK_ALIGNMENT,
            GL_UNPACK_ROW_LENGTH,
            GL_UNPACK_SKIP_ROWS,
            GL_UNPACK_SKIP_PIXELS,
            GL_PIXEL_UNPACK_BUFFER_BINDING,
            GL_PIXEL_UNPACK_BUFFER,
        ),
    };
    let mut state = PixelStore {
        alignment: 0,
        row_length: 0,
        skip_rows: 0,
        skip_pixels: 0,
        buffer: 0,
    };
    unsafe {
        (gl.get_integerv)(alignment_name, &mut state.alignment);
        (gl.get_integerv)(row_name, &mut state.row_length);
        (gl.get_integerv)(rows_name, &mut state.skip_rows);
        (gl.get_integerv)(pixels_name, &mut state.skip_pixels);
        (gl.get_integerv)(binding_name, &mut state.buffer);
        (gl.bind_buffer)(buffer_target, 0);
        (gl.pixel_store_i)(alignment_name, 1);
        (gl.pixel_store_i)(row_name, 0);
        (gl.pixel_store_i)(rows_name, 0);
        (gl.pixel_store_i)(pixels_name, 0);
    }
    state
}

unsafe fn restore_transfer_state(gl: &Gl, pack: bool, state: PixelStore) {
    let (alignment_name, row_name, rows_name, pixels_name, buffer_target) = match pack {
        true => (
            GL_PACK_ALIGNMENT,
            GL_PACK_ROW_LENGTH,
            GL_PACK_SKIP_ROWS,
            GL_PACK_SKIP_PIXELS,
            GL_PIXEL_PACK_BUFFER,
        ),
        false => (
            GL_UNPACK_ALIGNMENT,
            GL_UNPACK_ROW_LENGTH,
            GL_UNPACK_SKIP_ROWS,
            GL_UNPACK_SKIP_PIXELS,
            GL_PIXEL_UNPACK_BUFFER,
        ),
    };
    unsafe {
        (gl.pixel_store_i)(alignment_name, state.alignment);
        (gl.pixel_store_i)(row_name, state.row_length);
        (gl.pixel_store_i)(rows_name, state.skip_rows);
        (gl.pixel_store_i)(pixels_name, state.skip_pixels);
        (gl.bind_buffer)(buffer_target, state.buffer as u32);
    }
}

unsafe fn allocate_from_surface(gl: &Gl, binding: &Binding, bytes: &[u8]) {
    let state = unsafe { set_transfer_state(gl, false) };
    unsafe {
        (gl.tex_image_2d)(
            GL_TEXTURE_RECTANGLE_ARB,
            0,
            binding.internal_format as i32,
            binding.width,
            binding.height,
            0,
            binding.format,
            binding.kind,
            bytes.as_ptr().cast(),
        );
        restore_transfer_state(gl, false, state);
    }
}

unsafe fn update_from_surface(gl: &Gl, binding: &Binding, bytes: &[u8]) {
    let state = unsafe { set_transfer_state(gl, false) };
    unsafe {
        (gl.tex_sub_image_2d)(
            GL_TEXTURE_RECTANGLE_ARB,
            0,
            0,
            0,
            binding.width,
            binding.height,
            binding.format,
            binding.kind,
            bytes.as_ptr().cast(),
        );
        restore_transfer_state(gl, false, state);
    }
}

fn upload_if_changed(gl: &Gl, binding: &Binding) {
    let surface = binding.surface();
    let mut revision = binding
        .revision
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if iosurface::content_revision_is_current(surface, &revision) {
        return;
    }
    let Some(row_bytes) = binding.visible_row_bytes() else {
        return;
    };
    let Ok(rows) = (unsafe {
        iosurface::copy_plane_rows(surface, binding.plane, row_bytes, binding.height as usize)
    }) else {
        return;
    };
    let state = unsafe { set_transfer_state(gl, false) };
    unsafe {
        (gl.tex_sub_image_2d)(
            binding.target(),
            0,
            0,
            0,
            binding.width,
            binding.height,
            binding.format,
            binding.kind,
            rows.bytes.as_ptr().cast(),
        );
        restore_transfer_state(gl, false, state);
    }
    *revision = rows.revision;
}

impl Binding {
    fn target(&self) -> u32 {
        GL_TEXTURE_RECTANGLE_ARB
    }
}

thread_local! {
    static READBACK_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn download(gl: &Gl, binding: &Binding) {
    let Some(row_bytes) = binding.visible_row_bytes() else {
        return;
    };
    let Some(length) = row_bytes.checked_mul(binding.height as usize) else {
        return;
    };
    READBACK_SCRATCH.with(|scratch| {
        let mut bytes = scratch.borrow_mut();
        if bytes.len() < length {
            let additional = length - bytes.len();
            if bytes.try_reserve(additional).is_err() {
                return;
            }
            bytes.resize(length, 0);
        }
        let slice = &mut bytes[..length];
        let state = unsafe { set_transfer_state(gl, true) };
        unsafe {
            (gl.get_tex_image)(
                binding.target(),
                0,
                binding.format,
                binding.kind,
                slice.as_mut_ptr().cast(),
            );
            restore_transfer_state(gl, true, state);
        }
        let Ok(revision) = (unsafe {
            iosurface::publish_gpu_plane_rows(
                binding.surface(),
                binding.plane,
                row_bytes,
                binding.height as usize,
                slice,
            )
        }) else {
            return;
        };
        *binding
            .revision
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = revision;
    });
}

/// `CGLError CGLTexImageIOSurface2D(...)`.
///
/// The native wrapper locks the supplied CGL context and forwards the surface
/// ID plus this exact argument tuple to the renderer.  This backend records
/// the currently bound rectangle texture in the context's share group and
/// performs the first storage upload immediately.
pub unsafe extern "C" fn CGLTexImageIOSurface2D(
    context: CGLContextObj,
    target: u32,
    internal_format: u32,
    width: i32,
    height: i32,
    format: u32,
    kind: u32,
    surface: CFTypeRef,
    plane: u32,
) -> i32 {
    let Some(receiver) = handle_in(context) else {
        return K_CGL_BAD_CONTEXT;
    };
    if CURRENT.get() != receiver {
        return K_CGL_BAD_CONTEXT;
    }
    if target != GL_TEXTURE_RECTANGLE_ARB {
        return K_CGL_BAD_ENUMERATION;
    }
    if surface.is_null() || !iosurface::is_surface(surface) {
        return K_CGL_BAD_ADDRESS;
    }
    if width <= 0 || height <= 0 {
        return K_CGL_BAD_VALUE;
    }
    let Some(bytes_per_pixel) = bytes_per_pixel(internal_format, format, kind) else {
        return K_CGL_BAD_ENUMERATION;
    };
    let plane = plane as usize;
    let Some((plane_width, plane_height)) = plane_extent(surface, plane) else {
        return K_CGL_BAD_VALUE;
    };
    if width as usize > plane_width || height as usize > plane_height {
        return K_CGL_BAD_VALUE;
    }
    let Some(row_bytes) = (width as usize).checked_mul(bytes_per_pixel) else {
        return K_CGL_BAD_VALUE;
    };
    let Some(gl) = gl() else {
        return K_CGL_BAD_CONTEXT;
    };
    let mut texture = 0;
    unsafe { (gl.get_integerv)(GL_TEXTURE_BINDING_RECTANGLE_ARB, &mut texture) };
    if texture <= 0 {
        return K_CGL_BAD_VALUE;
    }
    let key = TextureKey {
        group: share_root(receiver) as usize,
        target,
        texture: texture as u32,
    };
    let previous = binding_for(key.group, key.target, key.texture);
    if let Some(ref prev) = previous {
        let was_dirty = {
            let mut tracker = write_tracker()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            commit_pending_thread_draw_locked(&mut tracker);
            tracker.take_key_if_dirty(key)
        };
        if was_dirty {
            download(gl, prev);
        }
        // Rebinding the exact same surface/plane/format onto the same texture
        // needs at most an in-place subimage upload when its revision advanced,
        // and nothing at all when its revision is already current.
        if unsafe { iosurface::same_backing(prev.surface(), surface) }
            && prev.plane == plane
            && prev.width == width
            && prev.height == height
            && prev.internal_format == internal_format
            && prev.format == format
            && prev.kind == kind
        {
            upload_if_changed(gl, prev);
            let mut tracker = write_tracker()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            commit_pending_thread_draw_locked(&mut tracker);
            tracker.on_surface_bound(key);
            return K_CGL_NO_ERROR;
        }
    }
    let Ok(rows) =
        (unsafe { iosurface::copy_plane_rows(surface, plane, row_bytes, height as usize) })
    else {
        return K_CGL_BAD_VALUE;
    };
    let same_storage = previous.as_ref().is_some_and(|prev| {
        prev.width == width
            && prev.height == height
            && prev.internal_format == internal_format
            && prev.format == format
            && prev.kind == kind
    });
    // SAFETY: a validated IOSurface, retained for the binding's lifetime.
    let retained = unsafe { corefoundation::api::CFRetain(surface) };
    let binding = Arc::new(Binding {
        surface: retained as usize,
        plane,
        width,
        height,
        internal_format,
        format,
        kind,
        bytes_per_pixel,
        revision: Mutex::new(rows.revision),
    });
    if same_storage {
        unsafe { update_from_surface(gl, &binding, &rows.bytes) };
    } else {
        unsafe { allocate_from_surface(gl, &binding, &rows.bytes) };
    }
    bindings()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key, binding);
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.on_surface_bound(key);
    K_CGL_NO_ERROR
}

/// Called after the driver has rebound a texture.  A changed IOSurface
/// publication becomes visible at this boundary.
pub fn texture_bound(target: u32, texture: u32) {
    let (Some(group), Some(gl)) = (current_group(), gl()) else {
        return;
    };
    if let Some(binding) = binding_for(group, target, texture) {
        upload_if_changed(gl, &binding);
    }
}

/// A normal glTexImage2D or glCopyTexImage2D replaces the live IOSurface storage.
pub fn texture_respecified(target: u32) {
    let (Some(group), Some(gl)) = (current_group(), gl()) else {
        return;
    };
    let binding_name = match target {
        GL_TEXTURE_RECTANGLE_ARB => GL_TEXTURE_BINDING_RECTANGLE_ARB,
        _ => return,
    };
    let mut texture = 0;
    unsafe { (gl.get_integerv)(binding_name, &mut texture) };
    if texture <= 0 {
        return;
    }
    let key = TextureKey {
        group,
        target,
        texture: texture as u32,
    };
    bindings()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&key);
    write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .texture_respecified(key);
}

/// Called after `glTexSubImage2D` or `glCopyTexSubImage2D` updates level 0 of
/// `target`.
pub fn texture_modified(target: u32) {
    if target != GL_TEXTURE_RECTANGLE_ARB {
        return;
    }
    let (Some((context, group)), Some(gl)) = (current_context_and_group(), gl()) else {
        return;
    };
    let mut texture = 0;
    unsafe { (gl.get_integerv)(GL_TEXTURE_BINDING_RECTANGLE_ARB, &mut texture) };
    if texture <= 0 {
        return;
    }
    let key = TextureKey {
        group,
        target,
        texture: texture as u32,
    };
    if binding_for(group, target, texture as u32).is_some() {
        write_tracker()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mark_texture_dirty(context, key);
    }
}

/// Called after `glBindFramebuffer` / `glBindFramebufferEXT`.
pub fn framebuffer_bound(target: u32, framebuffer: u32) {
    let Some((context, _)) = current_context_and_group() else {
        return;
    };
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.bind_framebuffer(context, target, framebuffer);
}

/// Called after `glDeleteFramebuffers` / `glDeleteFramebuffersEXT`.
pub unsafe fn framebuffers_deleted(count: i32, framebuffers: *const u32) {
    let Some((context, _)) = current_context_and_group() else {
        return;
    };
    if count <= 0 || framebuffers.is_null() {
        return;
    }
    // SAFETY: the GL call's own contract supplies `count` readable names.
    let deleted = unsafe { std::slice::from_raw_parts(framebuffers, count as usize) };
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.delete_framebuffers(context, deleted);
}

/// Called after `glFramebufferTexture2D` / `glFramebufferTexture2DEXT`.
pub fn framebuffer_texture_2d(
    target: u32,
    attachment: u32,
    textarget: u32,
    texture: u32,
    level: i32,
) {
    let Some((context, group)) = current_context_and_group() else {
        return;
    };
    let rectangle_texture =
        (texture != 0 && textarget == GL_TEXTURE_RECTANGLE_ARB && level == 0).then_some(texture);
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.set_framebuffer_attachment(context, group, target, attachment, rectangle_texture);
}

/// Called after `glFramebufferTexture` / `glFramebufferTextureEXT`.
pub fn framebuffer_texture(target: u32, attachment: u32, texture: u32, level: i32) {
    let Some((context, group)) = current_context_and_group() else {
        return;
    };
    let rectangle_texture = (texture != 0 && level == 0).then_some(texture);
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.set_framebuffer_attachment(context, group, target, attachment, rectangle_texture);
}

/// Called after any non-2D/renderbuffer framebuffer attachment call replaces
/// `(target, attachment)`.
pub fn framebuffer_attachment_replaced(target: u32, attachment: u32) {
    let Some((context, group)) = current_context_and_group() else {
        return;
    };
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.set_framebuffer_attachment(context, group, target, attachment, None);
}

/// Texture deletion releases every IOSurface binding for those names in the
/// current share group.
pub unsafe fn textures_deleted(count: i32, textures: *const u32) {
    let Some(group) = current_group() else {
        return;
    };
    if count <= 0 || textures.is_null() {
        return;
    }
    // SAFETY: the GL call's own contract supplies `count` readable names.
    let deleted = unsafe { std::slice::from_raw_parts(textures, count as usize) };
    bindings()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|key, _| key.group != group || !deleted.contains(&key.texture));
    let mut tracker = write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    commit_pending_thread_draw_locked(&mut tracker);
    tracker.textures_deleted(group, deleted);
}

fn flush_current_context() {
    let Some((context, group)) = current_context_and_group() else {
        return;
    };
    let dirty_keys = {
        let mut tracker = write_tracker()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        commit_pending_thread_draw_locked(&mut tracker);
        tracker.take_dirty_for_flush(context, group)
    };
    if dirty_keys.is_empty() {
        return;
    }
    let list: Vec<(u32, Arc<Binding>)> = {
        let map = bindings().lock().unwrap_or_else(|error| error.into_inner());
        dirty_keys
            .into_iter()
            .filter_map(|key| {
                map.get(&key)
                    .map(|binding| (key.texture, Arc::clone(binding)))
            })
            .collect()
    };
    if list.is_empty() {
        return;
    }
    let Some(gl) = gl() else {
        return;
    };
    let mut original = 0;
    unsafe { (gl.get_integerv)(GL_TEXTURE_BINDING_RECTANGLE_ARB, &mut original) };
    for (texture, binding) in list {
        unsafe { (gl.bind_texture)(binding.target(), texture) };
        download(gl, &binding);
    }
    unsafe { (gl.bind_texture)(GL_TEXTURE_RECTANGLE_ARB, original.max(0) as u32) };
}

/// A producer `glFlush` makes its completed IOSurface-backed texture writes
/// visible to CPU and to another context's next bind.
pub fn textures_flushed() {
    flush_current_context();
}

/// A producer `glFinish` or `glFenceSync` forces every pending IOSurface write
/// on the current context into shared backing memory immediately.
pub fn textures_synced() {
    flush_current_context();
}

/// Release per-context framebuffer tracking when a context is destroyed.
pub fn release_context(context: usize) {
    if PENDING_DRAW_CONTEXT.get() == context {
        PENDING_DRAW_CONTEXT.set(0);
    }
    write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .release_context(context);
}

/// Release bindings when the last root context of a share group is destroyed.
pub fn release_group(group: usize) {
    bindings()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|key, _| key.group != group);
    write_tracker()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .release_group(group);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_iosurface_formats_have_exact_row_sizes() {
        assert_eq!(
            bytes_per_pixel(GL_RGBA, GL_BGRA, GL_UNSIGNED_INT_8_8_8_8_REV),
            Some(4)
        );
        assert_eq!(bytes_per_pixel(GL_RED, GL_RED, GL_UNSIGNED_BYTE), Some(1));
        assert_eq!(bytes_per_pixel(GL_RG, GL_RG, GL_UNSIGNED_BYTE), Some(2));
        assert_eq!(bytes_per_pixel(GL_RGBA, GL_RGBA, GL_HALF_APPLE), Some(8));
        assert_eq!(
            bytes_per_pixel(GL_RGBA, GL_BGRA, GL_UNSIGNED_INT_2_10_10_10_REV),
            Some(4)
        );
    }

    #[test]
    fn unsupported_format_conversion_is_refused() {
        assert_eq!(bytes_per_pixel(GL_RGBA, GL_RED, GL_UNSIGNED_BYTE), None);
        assert_eq!(bytes_per_pixel(GL_RGB, GL_RGBA, GL_HALF_APPLE), None);
    }

    const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;

    #[cfg(target_os = "linux")]
    #[test]
    fn repeated_flush_publishes_an_in_use_surface_with_its_framebuffer_still_bound() {
        const CHILD: &str = "ROSEMARY_IOSURFACE_GL_TEST";
        if std::env::var_os(CHILD).is_none() {
            if !sdl3::available() {
                eprintln!("SDL3 unavailable, skipping OpenGL publication exercise");
                return;
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "opengl::opengl_iosurface::tests::repeated_flush_publishes_an_in_use_surface_with_its_framebuffer_still_bound",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("SDL_VIDEO_DRIVER", "offscreen")
                .env("SDL_VIDEODRIVER", "offscreen")
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        use corefoundation::api::CFRelease;
        use corefoundation::callbacks::Policy;
        use corefoundation::collections::{Number, new_dictionary, new_number};
        use std::ffi::CStr;

        unsafe fn proc<F: Copy>(name: &CStr) -> F {
            const { assert!(size_of::<F>() == size_of::<*mut c_void>()) };
            let address = sdl3::video::gl_proc_address(name).expect("OpenGL entry point");
            unsafe { std::mem::transmute_copy(&address) }
        }

        crate::bootstrap();
        let mut format = std::ptr::null_mut();
        let mut ctx = std::ptr::null_mut();
        unsafe {
            assert_eq!(
                super::super::CGLChoosePixelFormat(&0, &mut format, std::ptr::null_mut()),
                0
            );
            assert_eq!(
                super::super::CGLCreateContext(format, std::ptr::null_mut(), &mut ctx),
                0
            );
            super::super::CGLReleasePixelFormat(format);
            assert_eq!(super::super::CGLSetCurrentContext(ctx), 0);
        }
        let gl = gl().expect("offscreen GL context");
        let options = [
            ("IOSurfaceWidth", 2),
            ("IOSurfaceHeight", 2),
            ("IOSurfaceBytesPerElement", 4),
            (
                "IOSurfacePixelFormat",
                i64::from(iosurface::PIXEL_FORMAT_BGRA),
            ),
        ]
        .map(|(name, value)| {
            let key = corefoundation::base::interned_name(name) as usize as CFTypeRef;
            (key, new_number(Number::Integer(value)))
        });
        let properties = new_dictionary(
            &options,
            Policy::from_key_callbacks(),
            Policy::from_type_callbacks(),
            false,
        );
        unsafe {
            for (_, value) in options {
                CFRelease(value);
            }
            let surface = iosurface::IOSurfaceCreate(properties);
            CFRelease(properties);
            assert!(!surface.is_null());
            iosurface::IOSurfaceIncrementUseCount(surface);

            let gen_textures: unsafe extern "C" fn(i32, *mut u32) = proc(c"glGenTextures");
            let gen_framebuffers: unsafe extern "C" fn(i32, *mut u32) = proc(c"glGenFramebuffers");
            let bind_framebuffer: unsafe extern "C" fn(u32, u32) = proc(c"glBindFramebuffer");
            let attach_texture: unsafe extern "C" fn(u32, u32, u32, u32, i32) =
                proc(c"glFramebufferTexture2D");
            let framebuffer_status: unsafe extern "C" fn(u32) -> u32 =
                proc(c"glCheckFramebufferStatus");
            let clear_color: unsafe extern "C" fn(f32, f32, f32, f32) = proc(c"glClearColor");
            let clear: unsafe extern "C" fn(u32) = proc(c"glClear");
            let flush: unsafe extern "C" fn() = proc(c"glFlush");
            let mut texture = 0;
            gen_textures(1, &mut texture);
            (gl.bind_texture)(GL_TEXTURE_RECTANGLE_ARB, texture);
            assert_eq!(
                CGLTexImageIOSurface2D(
                    ctx,
                    GL_TEXTURE_RECTANGLE_ARB,
                    GL_RGBA8,
                    2,
                    2,
                    GL_BGRA,
                    GL_UNSIGNED_INT_8_8_8_8_REV,
                    surface,
                    0
                ),
                0
            );

            let mut fbo = 0;
            gen_framebuffers(1, &mut fbo);
            bind_framebuffer(GL_FRAMEBUFFER, fbo);
            framebuffer_bound(GL_FRAMEBUFFER, fbo);
            attach_texture(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_RECTANGLE_ARB,
                texture,
                0,
            );
            framebuffer_texture_2d(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_RECTANGLE_ARB,
                texture,
                0,
            );
            assert_eq!(framebuffer_status(GL_FRAMEBUFFER), 0x8CD5); // GL_FRAMEBUFFER_COMPLETE
            for (red, green) in [(1.0, 0.0), (0.0, 1.0)] {
                clear_color(red, green, 0.0, 1.0);
                clear(0x4000); // GL_COLOR_BUFFER_BIT
                framebuffer_drawn();
                flush();
                textures_flushed();
                let rows = iosurface::copy_plane_rows(surface, 0, 8, 2).expect("published texture");
                assert_eq!(
                    &rows.bytes[..4],
                    &[0, (green * 255.0) as u8, (red * 255.0) as u8, 255]
                );
            }
            iosurface::IOSurfaceDecrementUseCount(surface);
            CFRelease(surface);
            super::super::CGLReleaseContext(ctx);
        }
    }

    fn dirty_keys(tracker: &mut WriteTracker, ctx: usize, group: usize) -> Vec<TextureKey> {
        tracker.take_dirty_for_flush(ctx, group)
    }

    #[test]
    fn sampled_only_bindings_are_never_marked_dirty_on_flush() {
        let mut tracker = WriteTracker::default();
        let group = 0x1000;
        let ctx = 0x2000;
        for tex in 1..=64 {
            tracker.on_surface_bound(TextureKey {
                group,
                target: GL_TEXTURE_RECTANGLE_ARB,
                texture: tex,
            });
        }
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());

        // Binding a read-only FBO does not mark its attachment dirty.
        tracker.bind_framebuffer(ctx, GL_READ_FRAMEBUFFER, 3);
        tracker.set_framebuffer_attachment(
            ctx,
            group,
            GL_READ_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            Some(5),
        );
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());
    }

    #[test]
    fn draw_fbo_and_tex_sub_image_dirty_tracking_is_exact() {
        let mut tracker = WriteTracker::default();
        let group = 0x1000;
        let ctx = 0x2000;
        let sibling_ctx = 0x2008;
        let render_target = TextureKey {
            group,
            target: GL_TEXTURE_RECTANGLE_ARB,
            texture: 10,
        };
        let subimage_target = TextureKey {
            group,
            target: GL_TEXTURE_RECTANGLE_ARB,
            texture: 11,
        };

        // Attach render_target to draw FBO 1 without drawing: neither binding
        // nor unbinding an untouched FBO marks its attachment dirty.
        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 1);
        tracker.set_framebuffer_attachment(
            ctx,
            group,
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            Some(10),
        );
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());
        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 0);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());

        // Drawing while FBO 1 is bound marks render_target dirty, and unbinding
        // FBO 1 before flush preserves that dirty state for the next flush.
        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 1);
        tracker.record_draw(ctx);
        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 0);
        assert_eq!(dirty_keys(&mut tracker, ctx, group), vec![render_target]);
        // Subsequent flushes with FBO 0 bound do zero readbacks.
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());

        // Rebinding FBO 1, drawing, flushing mid-pass, drawing more, unbinding
        // FBO 1, and flushing at end-of-frame flushes on each draw pass, does
        // NOT re-download when FBO 1 stays bound with zero draws, and never
        // touches a sibling context in the same share group.
        tracker.bind_framebuffer(ctx, GL_DRAW_FRAMEBUFFER, 1);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());
        tracker.record_draw(ctx);
        assert!(dirty_keys(&mut tracker, sibling_ctx, group).is_empty());
        assert_eq!(dirty_keys(&mut tracker, ctx, group), vec![render_target]);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());
        tracker.record_draw(ctx);
        tracker.bind_framebuffer(ctx, GL_DRAW_FRAMEBUFFER, 0);
        assert_eq!(dirty_keys(&mut tracker, ctx, group), vec![render_target]);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());

        // Drawing and then detaching COLOR0 on an active draw FBO flushes the
        // detached target once, then leaves it clean.
        tracker.bind_framebuffer(ctx, GL_DRAW_FRAMEBUFFER, 1);
        tracker.record_draw(ctx);
        tracker.set_framebuffer_attachment(
            ctx,
            group,
            GL_DRAW_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            None,
        );
        assert_eq!(dirty_keys(&mut tracker, ctx, group), vec![render_target]);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());

        // Direct glTexSubImage2D / glCopyTexSubImage2D writes flush once.
        tracker.mark_texture_dirty(ctx, subimage_target);
        assert_eq!(dirty_keys(&mut tracker, ctx, group), vec![subimage_target]);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());
    }

    #[test]
    fn deleting_texture_clears_fbo_attachment_for_reused_gl_names() {
        let mut tracker = WriteTracker::default();
        let group = 0x3000;
        let ctx = 0x4000;

        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 7);
        tracker.set_framebuffer_attachment(
            ctx,
            group,
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            Some(42),
        );
        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 0);
        tracker.textures_deleted(group, &[42]);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());

        // Name 42 reused for a sampled-only IOSurface must not inherit FBO 7.
        tracker.on_surface_bound(TextureKey {
            group,
            target: GL_TEXTURE_RECTANGLE_ARB,
            texture: 42,
        });
        tracker.bind_framebuffer(ctx, GL_FRAMEBUFFER, 7);
        assert!(dirty_keys(&mut tracker, ctx, group).is_empty());
    }
}
