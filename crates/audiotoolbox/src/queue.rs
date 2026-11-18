//! `AudioQueue` playback, on an SDL stream.
//!
//! A queue owns buffers the program fills and enqueues; the device consumes
//! them in order and hands each back through the output callback to be filled
//! again. Here a buffer is consumed when SDL's stream takes its bytes, so the
//! callback runs on SDL's audio thread rather than the run loop the program
//! named. SDL 3's own CoreAudio backend is the program this was written for,
//! and its callback only needs to be serialized, which SDL's thread is.

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

const SUCCESS: i32 = 0;
const PARAM_ERR: i32 = -50;
/// `kAudioQueueErr_InvalidBuffer`.
const INVALID_BUFFER: i32 = -66687;
/// `kAudioQueueErr_BufferEmpty`.
const BUFFER_EMPTY: i32 = -66686;
/// `kAudioQueueErr_InvalidProperty`.
const INVALID_PROPERTY: i32 = -66684;
/// `kAudioQueueErr_CannotStart`.
const CANNOT_START: i32 = -66681;
/// `kAudioQueueErr_InvalidDevice`.
const INVALID_DEVICE: i32 = -66680;
/// `kAudioQueueErr_InvalidRunState`.
const INVALID_RUN_STATE: i32 = -66678;
/// `kAudioQueueErr_EnqueueDuringReset`.
const ENQUEUE_DURING_RESET: i32 = -66632;
/// `kAudioFormatUnsupportedDataFormatError`, `'fmt?'`.
const UNSUPPORTED_FORMAT: i32 = i32::from_be_bytes(*b"fmt?");

/// `kAudioQueueProperty_CurrentDevice`.
const PROPERTY_CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");
/// `kAudioQueueProperty_ChannelLayout`.
const PROPERTY_CHANNEL_LAYOUT: u32 = u32::from_be_bytes(*b"aqcl");

/// `kAudioFormatLinearPCM` and the `AudioFormatFlags` that matter for it.
const FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const IS_FLOAT: u32 = 1 << 0;
const IS_BIG_ENDIAN: u32 = 1 << 1;
const IS_SIGNED_INTEGER: u32 = 1 << 2;
const IS_NON_INTERLEAVED: u32 = 1 << 5;

/// `AudioStreamBasicDescription`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Format {
    pub sample_rate: f64,
    pub format_id: u32,
    pub format_flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<Format>() == 40);

/// `AudioQueueBuffer`. The program writes `mAudioData` and `mAudioDataByteSize`
/// and reads the rest, so the layout is ABI.
#[repr(C)]
pub struct Buffer {
    pub capacity: u32,
    pub data: *mut c_void,
    pub byte_size: u32,
    pub user_data: *mut c_void,
    pub packet_description_capacity: u32,
    pub packet_descriptions: *mut c_void,
    pub packet_description_count: u32,
}

const _: () = assert!(size_of::<Buffer>() == 56);

/// `AudioQueueOutputCallback`: `(inUserData, inAQ, inBuffer)`.
pub type OutputCallback = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut Buffer);

/// The SDL spec a description asks for, or `None` for one SDL cannot name.
///
/// Refused rather than converted: a layout read as another plays as noise.
fn sdl_spec(format: &Format) -> Option<sdl3::AudioSpec> {
    if format.format_id != FORMAT_LINEAR_PCM
        || format.sample_rate <= 0.0
        || format.channels_per_frame == 0
    {
        return None;
    }
    let flags = format.format_flags;
    // One interleaved buffer is all `AudioQueueBuffer` has room for.
    if flags & IS_NON_INTERLEAVED != 0 && format.channels_per_frame > 1 {
        return None;
    }
    if format.bytes_per_frame != format.channels_per_frame * format.bits_per_channel / 8 {
        return None;
    }
    use sdl3::audio::format::*;
    let big = flags & IS_BIG_ENDIAN != 0;
    let sdl_format = match (
        flags & IS_FLOAT != 0,
        flags & IS_SIGNED_INTEGER != 0,
        format.bits_per_channel,
    ) {
        (true, _, 32) => [F32, F32BE][big as usize],
        (false, true, 32) => [S32, S32BE][big as usize],
        (false, true, 16) => [S16, S16BE][big as usize],
        (false, true, 8) => S8,
        (false, false, 8) => U8,
        _ => return None,
    };
    Some(sdl3::AudioSpec {
        format: sdl_format,
        channels: format.channels_per_frame as i32,
        freq: format.sample_rate as i32,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Playback {
    Stopped,
    Running,
    Paused,
    Draining,
}

#[derive(Clone, Copy)]
enum StreamAction {
    Resume,
    Pause,
    Stop,
    Destroy,
}

struct StreamCommand {
    action: StreamAction,
    generation: u64,
    reply: Option<Sender<i32>>,
}

struct Queue {
    callback: OutputCallback,
    user_data: *mut c_void,
    commands: Sender<StreamCommand>,
    /// Every buffer allocated on this queue, freed with it.
    buffers: Vec<*mut Buffer>,
    enqueued: VecDeque<*mut Buffer>,
    playback: Playback,
    generation: u64,
    feed_enabled: bool,
    callback_active: bool,
    /// The SDL callback can finish a drain after the public handle closes.
    disposed: bool,
}

// SAFETY: all buffer and callback state is protected by the queue's mutex.
unsafe impl Send for Queue {}

static QUEUES: Mutex<Vec<(usize, Arc<Mutex<Queue>>)>> = Mutex::new(Vec::new());

thread_local! {
    static IN_AUDIO_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

fn queue_for_any(handle: *mut c_void) -> Option<Arc<Mutex<Queue>>> {
    QUEUES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(h, _)| *h == handle as usize)
        .map(|(_, q)| Arc::clone(q))
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

impl Queue {
    fn change_playback(&mut self, playback: Playback) {
        self.generation = self.generation.wrapping_add(1);
        self.playback = playback;
    }

    fn command(&self, action: StreamAction, reply: Option<Sender<i32>>) -> i32 {
        match self.commands.send(StreamCommand {
            action,
            generation: self.generation,
            reply,
        }) {
            Ok(()) => SUCCESS,
            Err(_) => INVALID_DEVICE,
        }
    }

    fn end_drain(&mut self) {
        self.change_playback(Playback::Stopped);
        self.feed_enabled = false;
        self.enqueued.clear();
        self.command(
            if self.disposed {
                StreamAction::Destroy
            } else {
                StreamAction::Pause
            },
            None,
        );
    }
}

/// The sole owner of SDL device operations. It may wait for SDL to finish a
/// callback, so the callback submits commands without waiting for replies.
fn control_stream(
    queue: Arc<Mutex<Queue>>,
    stream: sdl3::AudioStream,
    commands: Receiver<StreamCommand>,
) {
    while let Ok(StreamCommand {
        action,
        generation,
        reply,
    }) = commands.recv()
    {
        let (status, destroyed) = match action {
            StreamAction::Resume => {
                // SAFETY: the controller owns the device and has not destroyed it.
                let resumed = unsafe { sdl3::audio::resume(stream) };
                let mut q = lock(&queue);
                let current = q.generation == generation;
                if resumed {
                    // A failed or superseded resume cannot authorize feed.
                    if current {
                        q.feed_enabled = true;
                    }
                    (SUCCESS, false)
                } else {
                    if current {
                        if q.playback == Playback::Draining {
                            q.end_drain();
                        } else {
                            q.change_playback(Playback::Stopped);
                            q.feed_enabled = false;
                        }
                    }
                    (CANNOT_START, false)
                }
            }
            StreamAction::Pause | StreamAction::Stop => {
                // SAFETY: this is the live stream owned by the controller.
                unsafe {
                    sdl3::audio::pause(stream);
                    if matches!(action, StreamAction::Stop) {
                        sdl3::audio::clear(stream);
                    }
                }
                (SUCCESS, false)
            }
            StreamAction::Destroy => {
                let handle = Arc::as_ptr(&queue) as usize;
                QUEUES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(key, _)| *key != handle);
                // SDL finishes any active feed before releasing the stream.
                unsafe { sdl3::audio::destroy(stream) };
                let buffers = std::mem::take(&mut lock(&queue).buffers);
                for buffer in buffers {
                    unsafe { free_buffer(buffer) };
                }
                (SUCCESS, true)
            }
        };
        if let Some(reply) = reply {
            let _ = reply.send(status);
        }
        if destroyed {
            return;
        }
    }
}

fn in_callback() -> bool {
    IN_AUDIO_CALLBACK.get()
}

/// SDL's stream callback: hand it enqueued buffers until it has what it asked
/// for, giving each back to the program as it goes.
///
/// # Safety
///
/// `userdata` is the queue handle `AudioQueueNewOutput` opened the stream with.
unsafe extern "C" fn feed(
    userdata: *mut c_void,
    stream: sdl3::AudioStream,
    additional: i32,
    _total: i32,
) {
    let Some(queue) = queue_for_any(userdata) else {
        return;
    };
    let mut wanted = additional.max(0) as usize;
    while wanted > 0 {
        let (buffer, callback, user_data) = {
            let mut q = lock(&queue);
            if !q.feed_enabled {
                return;
            }
            let Some(buffer) = q.enqueued.pop_front() else {
                if q.playback == Playback::Draining {
                    let generation = q.generation;
                    drop(q);
                    // This runs on SDL's stream callback, with no queue lock.
                    // Flushing lets a converter deliver its final samples.
                    let empty = unsafe {
                        sdl3::audio::flush(stream);
                        sdl3::audio::queued(stream) <= 0
                    };
                    if empty {
                        let mut q = lock(&queue);
                        if q.generation == generation {
                            q.end_drain();
                        }
                    }
                }
                return;
            };
            q.callback_active = true;
            (buffer, q.callback, q.user_data)
        };
        // SAFETY: the buffer stays allocated through the active callback.
        let bytes = unsafe {
            let b = &*buffer;
            std::slice::from_raw_parts(b.data as *const u8, b.byte_size as usize)
        };
        unsafe { sdl3::audio::put(stream, bytes) };
        wanted = wanted.saturating_sub(bytes.len());

        let _darwin = darwin::tls::DarwinThread::enter();
        let previous = IN_AUDIO_CALLBACK.replace(true);
        darwin::call_as_darwin!(unsafe { callback(user_data, userdata, buffer) });
        IN_AUDIO_CALLBACK.set(previous);
        lock(&queue).callback_active = false;
    }
}

/// `OSStatus AudioQueueNewOutput(const AudioStreamBasicDescription *,
/// AudioQueueOutputCallback, void *, CFRunLoopRef, CFStringRef, UInt32,
/// AudioQueueRef *)`
///
/// # Safety
///
/// `format` must be readable and `out` writable.
pub unsafe extern "C" fn AudioQueueNewOutput(
    format: *const Format,
    callback: Option<OutputCallback>,
    user_data: *mut c_void,
    _run_loop: *mut c_void,
    _run_loop_mode: *mut c_void,
    _flags: u32,
    out: *mut *mut c_void,
) -> i32 {
    let (Some(callback), false, false) = (callback, format.is_null(), out.is_null()) else {
        return PARAM_ERR;
    };
    let format = unsafe { *format };
    let Some(spec) = sdl_spec(&format) else {
        coreaudio::trace(
            format_args!("AudioQueueNewOutput: unsupported format {format:?}"),
            UNSUPPORTED_FORMAT,
        );
        return UNSUPPORTED_FORMAT;
    };
    let (commands, receiver) = mpsc::channel();
    let queue = Arc::new(Mutex::new(Queue {
        callback,
        user_data,
        commands,
        buffers: Vec::new(),
        enqueued: VecDeque::new(),
        playback: Playback::Stopped,
        generation: 0,
        feed_enabled: false,
        callback_active: false,
        disposed: false,
    }));
    let handle = Arc::as_ptr(&queue) as *mut c_void;
    // SAFETY: SDL opens the stream paused; the handle is registered before start.
    let Some(stream) = (unsafe { sdl3::audio::open_playback(spec, Some(feed), handle) }) else {
        return INVALID_DEVICE;
    };
    let open_queue = Arc::clone(&queue);
    let address = stream as usize;
    if std::thread::Builder::new()
        .name("AudioQueue device".into())
        .spawn(move || control_stream(open_queue, address as sdl3::AudioStream, receiver))
        .is_err()
    {
        // SAFETY: the stream is still paused and there is no controller.
        unsafe { sdl3::audio::destroy(stream) };
        return INVALID_DEVICE;
    }
    QUEUES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((handle as usize, queue));
    coreaudio::trace(
        format_args!("AudioQueueNewOutput {handle:p} {format:?}"),
        SUCCESS,
    );
    unsafe { *out = handle };
    SUCCESS
}

/// `AudioQueueNewInput`. Recording through a queue is not implemented, and a
/// program told there is no device carries on without one.
pub unsafe extern "C" fn AudioQueueNewInput(
    _format: *const Format,
    _callback: *mut c_void,
    _user_data: *mut c_void,
    _run_loop: *mut c_void,
    _run_loop_mode: *mut c_void,
    _flags: u32,
    _out: *mut *mut c_void,
) -> i32 {
    coreaudio::trace(
        format_args!("AudioQueueNewInput: unsupported"),
        INVALID_DEVICE,
    );
    INVALID_DEVICE
}

/// `OSStatus AudioQueueAllocateBuffer(AudioQueueRef, UInt32, AudioQueueBufferRef *)`
pub unsafe extern "C" fn AudioQueueAllocateBuffer(
    handle: *mut c_void,
    capacity: u32,
    out: *mut *mut Buffer,
) -> i32 {
    let Some(queue) = queue_for_any(handle) else {
        return PARAM_ERR;
    };
    let mut q = lock(&queue);
    if q.disposed || out.is_null() {
        return PARAM_ERR;
    }
    let data = Box::into_raw(vec![0u8; capacity as usize].into_boxed_slice()) as *mut u8;
    let buffer = Box::into_raw(Box::new(Buffer {
        capacity,
        data: data.cast(),
        byte_size: 0,
        user_data: std::ptr::null_mut(),
        packet_description_capacity: 0,
        packet_descriptions: std::ptr::null_mut(),
        packet_description_count: 0,
    }));
    q.buffers.push(buffer);
    unsafe { *out = buffer };
    SUCCESS
}

/// # Safety
///
/// `buffer` must have come from [`AudioQueueAllocateBuffer`] and be in no
/// queue's lists any more.
unsafe fn free_buffer(buffer: *mut Buffer) {
    let b = unsafe { Box::from_raw(buffer) };
    let data = std::ptr::slice_from_raw_parts_mut(b.data as *mut u8, b.capacity as usize);
    drop(unsafe { Box::from_raw(data) });
}

/// `OSStatus AudioQueueFreeBuffer(AudioQueueRef, AudioQueueBufferRef)`
pub unsafe extern "C" fn AudioQueueFreeBuffer(handle: *mut c_void, buffer: *mut Buffer) -> i32 {
    let Some(queue) = queue_for_any(handle) else {
        return PARAM_ERR;
    };
    let mut q = lock(&queue);
    if q.disposed {
        return PARAM_ERR;
    }
    if q.playback != Playback::Stopped || q.callback_active {
        return INVALID_RUN_STATE;
    }
    let Some(index) = q.buffers.iter().position(|b| *b == buffer) else {
        return INVALID_BUFFER;
    };
    q.buffers.remove(index);
    q.enqueued.retain(|b| *b != buffer);
    unsafe { free_buffer(buffer) };
    SUCCESS
}

/// `OSStatus AudioQueueEnqueueBuffer(AudioQueueRef, AudioQueueBufferRef, UInt32,
/// const AudioStreamPacketDescription *)`
///
/// Packet descriptions describe compressed formats, which no queue here takes.
pub unsafe extern "C" fn AudioQueueEnqueueBuffer(
    handle: *mut c_void,
    buffer: *mut Buffer,
    _packet_count: u32,
    _packets: *const c_void,
) -> i32 {
    let Some(queue) = queue_for_any(handle) else {
        return PARAM_ERR;
    };
    let mut q = lock(&queue);
    if q.disposed {
        return PARAM_ERR;
    }
    if !q.buffers.contains(&buffer) {
        return INVALID_BUFFER;
    }
    if q.playback == Playback::Draining {
        return ENQUEUE_DURING_RESET;
    }
    // SAFETY: one of this queue's buffers.
    let b = unsafe { &*buffer };
    if b.byte_size == 0 {
        return BUFFER_EMPTY;
    }
    if b.byte_size > b.capacity {
        return PARAM_ERR;
    }
    q.enqueued.push_back(buffer);
    SUCCESS
}

/// Submit a control operation in the same order as its state transition.
/// Guest callbacks cannot wait for a worker that may be waiting on SDL.
fn control(
    handle: *mut c_void,
    immediate: bool,
    transition: impl FnOnce(&mut Queue) -> Result<Option<StreamAction>, i32>,
) -> i32 {
    let Some(queue) = queue_for_any(handle) else {
        return PARAM_ERR;
    };
    let mut q = lock(&queue);
    if q.disposed {
        return PARAM_ERR;
    }
    let action = match transition(&mut q) {
        Ok(Some(action)) => action,
        Ok(None) => return SUCCESS,
        Err(error) => return error,
    };
    if !immediate || in_callback() {
        return q.command(action, None);
    }
    let (reply, status) = mpsc::channel();
    let sent = q.command(action, Some(reply));
    drop(q);
    match sent {
        SUCCESS => status.recv().unwrap_or(INVALID_DEVICE),
        error => error,
    }
}

/// `OSStatus AudioQueueStart(AudioQueueRef, const AudioTimeStamp *)`
pub unsafe extern "C" fn AudioQueueStart(handle: *mut c_void, _start: *const c_void) -> i32 {
    control(handle, true, |q| {
        q.change_playback(Playback::Running);
        q.feed_enabled = false;
        Ok(Some(StreamAction::Resume))
    })
}

/// `OSStatus AudioQueuePause(AudioQueueRef)`
pub unsafe extern "C" fn AudioQueuePause(handle: *mut c_void) -> i32 {
    control(handle, true, |q| {
        if q.playback == Playback::Stopped {
            return Ok(None);
        }
        q.change_playback(Playback::Paused);
        q.feed_enabled = false;
        Ok(Some(StreamAction::Pause))
    })
}

fn drain(queue: &mut Queue) -> Option<StreamAction> {
    queue.change_playback(Playback::Draining);
    // Enqueue is refused in this state, so only the buffers already present
    // and SDL's converter tail remain eligible for playback.
    (!queue.feed_enabled).then_some(StreamAction::Resume)
}

/// `OSStatus AudioQueueStop(AudioQueueRef, Boolean inImmediate)`.
pub unsafe extern "C" fn AudioQueueStop(handle: *mut c_void, immediate: u8) -> i32 {
    control(handle, immediate != 0, |q| {
        if q.playback == Playback::Stopped {
            return Err(INVALID_RUN_STATE);
        }
        if immediate == 0 {
            return Ok(drain(q));
        }
        q.change_playback(Playback::Stopped);
        q.feed_enabled = false;
        q.enqueued.clear();
        Ok(Some(StreamAction::Stop))
    })
}

/// `OSStatus AudioQueueFlush(AudioQueueRef)`. A flush pushes a codec's
/// remaining frames out; linear PCM has none held back.
pub unsafe extern "C" fn AudioQueueFlush(handle: *mut c_void) -> i32 {
    control(handle, false, |_| Ok(None))
}

/// `OSStatus AudioQueueDispose(AudioQueueRef, Boolean inImmediate)`.
pub unsafe extern "C" fn AudioQueueDispose(handle: *mut c_void, immediate: u8) -> i32 {
    control(handle, immediate != 0, |q| {
        q.disposed = true;
        if immediate == 0 && q.playback != Playback::Stopped {
            return Ok(drain(q));
        }
        q.change_playback(Playback::Stopped);
        q.feed_enabled = false;
        q.enqueued.clear();
        Ok(Some(StreamAction::Destroy))
    })
}

/// `OSStatus AudioQueueSetProperty(AudioQueueRef, AudioQueuePropertyID, const
/// void *, UInt32)`
///
/// The device and the channel layout are accepted and not acted on: a queue
/// plays to the host's default device, in the channel order SDL defines, which
/// is the one the program's interleaved data is in for mono and stereo.
pub unsafe extern "C" fn AudioQueueSetProperty(
    handle: *mut c_void,
    id: u32,
    _data: *const c_void,
    _size: u32,
) -> i32 {
    if queue_for_any(handle).is_none_or(|queue| lock(&queue).disposed) {
        return PARAM_ERR;
    }
    let status = match id {
        PROPERTY_CURRENT_DEVICE | PROPERTY_CHANNEL_LAYOUT => SUCCESS,
        _ => INVALID_PROPERTY,
    };
    coreaudio::trace(
        format_args!(
            "AudioQueueSetProperty {handle:p} {}",
            coreaudio::trace_code(id)
        ),
        status,
    );
    status
}

exports::exports! {
    functions {
        "AudioQueueNewOutput" => AudioQueueNewOutput,
        "AudioQueueNewInput" => AudioQueueNewInput,
        "AudioQueueAllocateBuffer" => AudioQueueAllocateBuffer,
        "AudioQueueFreeBuffer" => AudioQueueFreeBuffer,
        "AudioQueueEnqueueBuffer" => AudioQueueEnqueueBuffer,
        "AudioQueueStart" => AudioQueueStart,
        "AudioQueuePause" => AudioQueuePause,
        "AudioQueueStop" => AudioQueueStop,
        "AudioQueueFlush" => AudioQueueFlush,
        "AudioQueueDispose" => AudioQueueDispose,
        "AudioQueueSetProperty" => AudioQueueSetProperty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interleaved(flags: u32, bits: u32, channels: u32) -> Format {
        Format {
            sample_rate: 48000.0,
            format_id: FORMAT_LINEAR_PCM,
            format_flags: flags,
            bytes_per_packet: channels * bits / 8,
            frames_per_packet: 1,
            bytes_per_frame: channels * bits / 8,
            channels_per_frame: channels,
            bits_per_channel: bits,
            reserved: 0,
        }
    }

    #[test]
    fn maps_the_formats_sdl_offers_a_queue() {
        use sdl3::audio::format::*;
        let cases = [
            (IS_FLOAT, 32, F32),
            (IS_FLOAT | IS_BIG_ENDIAN, 32, F32BE),
            (IS_SIGNED_INTEGER, 32, S32),
            (IS_SIGNED_INTEGER, 16, S16),
            (IS_SIGNED_INTEGER | IS_BIG_ENDIAN, 16, S16BE),
            (IS_SIGNED_INTEGER, 8, S8),
            (0, 8, U8),
        ];
        for (flags, bits, want) in cases {
            let spec = sdl_spec(&interleaved(flags, bits, 2)).expect("mapped");
            assert_eq!((spec.format, spec.channels, spec.freq), (want, 2, 48000));
        }
    }

    #[test]
    fn refuses_layouts_a_queue_buffer_cannot_hold() {
        let planar = interleaved(IS_FLOAT | IS_NON_INTERLEAVED, 32, 2);
        assert!(sdl_spec(&planar).is_none());
        let unpacked = Format {
            bytes_per_frame: 12,
            ..interleaved(IS_SIGNED_INTEGER, 16, 2)
        };
        assert!(sdl_spec(&unpacked).is_none());
        let aac = Format {
            format_id: u32::from_be_bytes(*b"aac "),
            ..interleaved(IS_FLOAT, 32, 2)
        };
        assert!(sdl_spec(&aac).is_none());
    }

    struct CallbackGate {
        entered: Sender<()>,
        release: Mutex<Receiver<()>>,
    }

    unsafe extern "C" fn hold_callback(
        user_data: *mut c_void,
        _queue: *mut c_void,
        _buffer: *mut Buffer,
    ) {
        // SAFETY: the test owns the gate until the callback has returned.
        let gate = unsafe { &*user_data.cast::<CallbackGate>() };
        let _ = gate.entered.send(());
        let _ = lock(&gate.release).recv_timeout(std::time::Duration::from_secs(5));
    }

    #[test]
    fn deferred_stop_and_dispose_return_while_sdl_is_in_an_output_callback() {
        const CHILD: &str = "ROSEMARY_AUDIOQUEUE_CALLBACK_TEST";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "queue::tests::deferred_stop_and_dispose_return_while_sdl_is_in_an_output_callback",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("SDL_AUDIO_DRIVER", "dummy")
                .env("SDL_AUDIODRIVER", "dummy")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        if !sdl3::available() {
            eprintln!("SDL3 unavailable, skipping AudioQueue callback exercise");
            return;
        }

        let timeout = std::time::Duration::from_secs(3);
        for dispose in [false, true] {
            let (entered, in_callback) = mpsc::channel();
            let (release_callback, release) = mpsc::channel();
            let gate = Box::into_raw(Box::new(CallbackGate {
                entered,
                release: Mutex::new(release),
            }));
            let mut queue = std::ptr::null_mut();
            let mut buffer = std::ptr::null_mut();
            unsafe {
                assert_eq!(
                    AudioQueueNewOutput(
                        &interleaved(IS_SIGNED_INTEGER, 16, 2),
                        Some(hold_callback),
                        gate.cast(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        0,
                        &mut queue,
                    ),
                    SUCCESS
                );
                assert_eq!(AudioQueueAllocateBuffer(queue, 4096, &mut buffer), SUCCESS);
                (*buffer).byte_size = 4096;
                assert_eq!(
                    AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null()),
                    SUCCESS
                );
                assert_eq!(AudioQueueStart(queue, std::ptr::null()), SUCCESS);
            }
            in_callback
                .recv_timeout(timeout)
                .expect("live SDL callback");
            let (finished, returned) = mpsc::channel();
            let handle = queue as usize;
            std::thread::spawn(move || {
                let status = unsafe {
                    if dispose {
                        AudioQueueDispose(handle as *mut c_void, 0)
                    } else {
                        AudioQueueStop(handle as *mut c_void, 0)
                    }
                };
                let _ = finished.send(status);
            });
            let status = returned.recv_timeout(timeout);
            if status == Ok(SUCCESS) {
                let expected = if dispose {
                    PARAM_ERR
                } else {
                    ENQUEUE_DURING_RESET
                };
                assert_eq!(
                    unsafe { AudioQueueEnqueueBuffer(queue, buffer, 0, std::ptr::null()) },
                    expected
                );
            }
            release_callback.send(()).unwrap();
            assert_eq!(status, Ok(SUCCESS), "asynchronous control waited for SDL");

            let start = std::time::Instant::now();
            while queue_for_any(queue)
                .is_some_and(|q| dispose || lock(&q).playback != Playback::Stopped)
            {
                assert!(start.elapsed() < timeout, "SDL never completed the drain");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !dispose {
                assert_eq!(unsafe { AudioQueueFreeBuffer(queue, buffer) }, SUCCESS);
                assert_eq!(unsafe { AudioQueueDispose(queue, 1) }, SUCCESS);
            }
            // SAFETY: the callback was released and finished before the drain.
            unsafe { drop(Box::from_raw(gate)) };
        }
    }
}
