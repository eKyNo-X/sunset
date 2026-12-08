//! `ISpatialAudioClient` on the output: the object format enumerator,
//! `ISpatialAudioObjectRenderStream` and its audio objects.
//!
//! What the title needs, as Sunset's start check replays it
//! (`sunset-hle/src/modules/audio/output.rs`, `spatial_stream()`): an object
//! format enumerator with at least one format, format 0 supported by
//! `IsAudioObjectFormatSupported`, then `ActivateSpatialAudioStream` with a
//! `VT_BLOB` of `SpatialAudioObjectRenderStreamActivationParams` (object
//! format, static object mask, minimum and maximum dynamic objects,
//! category, event, notification object) answering exactly `S_OK`. A stream's
//! user then waits for the event and runs a pass each time, as Windows'
//! documentation has it: `BeginUpdatingAudioObjects`, the `GetBuffer` of each
//! object (made with `ActivateSpatialAudioObject`, static types of the
//! stream's mask), then `EndUpdatingAudioObjects`.
//!
//! The format is 48 kHz 32-bit float mono, as Windows reports an object's
//! (`WAVEFORMATEXTENSIBLE`, front centre mask; Sunset's test of
//! `stream_params` shows the shape). A pass is 480 frames (10 ms). At the
//! end of a pass the objects given a buffer are mixed to stereo
//! (`output::gains`) and queued; the clock takes one pass a period. Static
//! objects may be any type of the stream's mask, once each; dynamic ones up
//! to the stream's maximum, though `GetMaxDynamicObjectCount` says 0, as
//! Windows does with spatial sound off.
//!
//! shortcut: an object a pass skips stays active (Windows ends an object
//! whose `GetBuffer` a pass does not call); `Reset` on a running stream is
//! accepted and changes nothing (Windows documents it for a stopped stream);
//! `GetService` serves nothing; the notification object is never called.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use windows_sys::core::GUID;

use super::output::{self, Running, Source};
use super::stats;
use super::{
    AUDCLNT_E_UNSUPPORTED_FORMAT, Class, E_INVALIDARG, E_NOINTERFACE, E_POINTER, Format, IID_IAUDIOFORMATENUMERATOR,
    IID_ISPATIALAUDIOCLIENT, IID_ISPATIALAUDIOOBJECT, IID_ISPATIALAUDIOOBJECTBASE, IID_ISPATIALAUDIOOBJECTRENDERSTREAM,
    IID_ISPATIALAUDIOOBJECTRENDERSTREAMBASE, IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORHRTF,
    IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORMETADATA, Object, PERIOD_FRAMES, S_OK, SPTLAUDCLNT_E_NO_MORE_OBJECTS,
    SPTLAUDCLNT_E_OBJECT_ALREADY_ACTIVE, SPTLAUDCLNT_E_OUT_OF_ORDER, SPTLAUDCLNT_E_RESOURCES_INVALIDATED,
    SPTLAUDCLNT_E_STATIC_OBJECT_NOT_AVAILABLE, SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE, Unknown, WaveFormat, data, first_time,
    guid_at, hand_out, lock, refused,
};

/// `AudioObjectType_Dynamic`, and every static type (front left to bottom
/// back right, then back centre).
const DYNAMIC: u32 = 0x1;
const STATIC_TYPES: u32 = 0x3_FFFE;
/// `AudioObjectType_FrontLeft | AudioObjectType_FrontRight`: the stereo
/// output's own bed.
const NATIVE_STATIC_MASK: u32 = 0x6;
const VT_BLOB: u16 = 65;
/// `SpatialAudioObjectRenderStreamActivationParams` (packed): 40 bytes; the
/// `...Params2` form adds the stream options.
const PARAMS_BYTES: u32 = 40;
/// Passes queued ahead of the clock at most: a caller that runs ahead loses
/// its oldest ones.
const QUEUED_PASSES: usize = 4;

/// A new spatial client, as `IMMDevice::Activate` hands it out.
pub(super) fn client() -> *mut c_void {
    hand_out(&CLIENT, SpatialClient)
}

/// Whether `format` is the objects' format.
fn object_format(format: Option<Format>) -> bool {
    format.is_some_and(|f| f.rate == Format::OBJECT.rate && f.channels == 1 && f.float && f.bits == 32)
}

/// Whether `kind` is one static type.
fn is_static(kind: u32) -> bool {
    kind & STATIC_TYPES == kind && kind.is_power_of_two()
}

// ISpatialAudioClient.

struct SpatialClient;

impl Class for SpatialClient {
    const NAME: &'static str = "ISpatialAudioClient";
    const IIDS: &'static [u128] = &[IID_ISPATIALAUDIOCLIENT];
}

#[repr(C)]
struct ClientMethods {
    unknown: Unknown<SpatialClient>,
    get_static_object_position: unsafe extern "win64" fn(*mut Object<SpatialClient>, u32, *mut f32, *mut f32, *mut f32) -> i32,
    get_native_static_object_type_mask: unsafe extern "win64" fn(*mut Object<SpatialClient>, *mut u32) -> i32,
    get_max_dynamic_object_count: unsafe extern "win64" fn(*mut Object<SpatialClient>, *mut u32) -> i32,
    get_supported_audio_object_format_enumerator: unsafe extern "win64" fn(*mut Object<SpatialClient>, *mut *mut c_void) -> i32,
    get_max_frame_count: unsafe extern "win64" fn(*mut Object<SpatialClient>, *const c_void, *mut u32) -> i32,
    is_audio_object_format_supported: unsafe extern "win64" fn(*mut Object<SpatialClient>, *const c_void) -> i32,
    is_spatial_audio_stream_available: unsafe extern "win64" fn(*mut Object<SpatialClient>, *const GUID, *const c_void) -> i32,
    activate_spatial_audio_stream: unsafe extern "win64" fn(*mut Object<SpatialClient>, *const c_void, *const GUID, *mut *mut c_void) -> i32,
}

static CLIENT: ClientMethods = ClientMethods {
    unknown: Unknown::METHODS,
    get_static_object_position,
    get_native_static_object_type_mask,
    get_max_dynamic_object_count,
    get_supported_audio_object_format_enumerator,
    get_max_frame_count,
    is_audio_object_format_supported,
    is_spatial_audio_stream_available,
    activate_spatial_audio_stream,
};

/// A static object's place on the unit sphere (x right, y up, z back): the
/// usual layout angles, front pair at 30 degrees, sides at 90, backs at 150,
/// tops and bottoms 45 degrees up or down.
fn static_position(kind: u32) -> Option<[f32; 3]> {
    let (azimuth, elevation): (f32, f32) = match kind {
        0x2 => (-30.0, 0.0),
        0x4 => (30.0, 0.0),
        0x8 | 0x10 => (0.0, 0.0),
        0x20 => (-90.0, 0.0),
        0x40 => (90.0, 0.0),
        0x80 => (-150.0, 0.0),
        0x100 => (150.0, 0.0),
        0x200 => (-30.0, 45.0),
        0x400 => (30.0, 45.0),
        0x800 => (-150.0, 45.0),
        0x1000 => (150.0, 45.0),
        0x2000 => (-30.0, -45.0),
        0x4000 => (30.0, -45.0),
        0x8000 => (-150.0, -45.0),
        0x1_0000 => (150.0, -45.0),
        0x2_0000 => (180.0, 0.0),
        _ => return None,
    };
    let (a, e) = (azimuth.to_radians(), elevation.to_radians());
    Some([a.sin() * e.cos(), e.sin(), -a.cos() * e.cos()])
}

unsafe extern "win64" fn get_static_object_position(_this: *mut Object<SpatialClient>, kind: u32, x: *mut f32, y: *mut f32, z: *mut f32) -> i32 {
    if x.is_null() || y.is_null() || z.is_null() {
        return E_POINTER;
    }
    let Some([px, py, pz]) = static_position(kind) else { return E_INVALIDARG };
    // SAFETY: the caller's out pointers.
    unsafe {
        x.write_unaligned(px);
        y.write_unaligned(py);
        z.write_unaligned(pz);
    }
    S_OK
}

unsafe extern "win64" fn get_native_static_object_type_mask(_this: *mut Object<SpatialClient>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write_unaligned(NATIVE_STATIC_MASK) };
    S_OK
}

unsafe extern "win64" fn get_max_dynamic_object_count(_this: *mut Object<SpatialClient>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write_unaligned(0) };
    S_OK
}

unsafe extern "win64" fn get_supported_audio_object_format_enumerator(_this: *mut Object<SpatialClient>, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(hand_out(&FORMATS, Formats { format: Format::OBJECT.wave_format() })) };
    S_OK
}

unsafe extern "win64" fn get_max_frame_count(_this: *mut Object<SpatialClient>, format: *const c_void, out: *mut u32) -> i32 {
    if out.is_null() || format.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's format and out pointer.
    unsafe {
        if !object_format(Format::read(format)) {
            return AUDCLNT_E_UNSUPPORTED_FORMAT;
        }
        out.write_unaligned(PERIOD_FRAMES as u32);
    }
    S_OK
}

unsafe extern "win64" fn is_audio_object_format_supported(_this: *mut Object<SpatialClient>, format: *const c_void) -> i32 {
    if format.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's format.
    if object_format(unsafe { Format::read(format) }) { S_OK } else { AUDCLNT_E_UNSUPPORTED_FORMAT }
}

/// The stream kinds served: the plain one (and its base).
fn stream_kind(asked: Option<u128>) -> Result<(), i32> {
    match asked {
        Some(IID_ISPATIALAUDIOOBJECTRENDERSTREAM | IID_ISPATIALAUDIOOBJECTRENDERSTREAMBASE) => Ok(()),
        Some(IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORHRTF | IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORMETADATA) => {
            refused(SpatialClient::NAME, "stream", asked);
            Err(SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE)
        }
        None => Err(E_POINTER),
        Some(_) => {
            refused(SpatialClient::NAME, "stream", asked);
            Err(E_NOINTERFACE)
        }
    }
}

unsafe extern "win64" fn is_spatial_audio_stream_available(_this: *mut Object<SpatialClient>, iid: *const GUID, _info: *const c_void) -> i32 {
    // SAFETY: the caller's interface id.
    match stream_kind(unsafe { guid_at(iid.cast()) }) {
        Ok(()) => S_OK,
        Err(E_NOINTERFACE) => SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE,
        Err(hr) => hr,
    }
}

/// `ActivateSpatialAudioStream(params, iid, out)`: `params` is a `VT_BLOB`
/// PROPVARIANT (type at 0, size at 8, data at 16) holding the activation
/// parameters (format at 0, static mask at 8, minimum and maximum dynamic
/// objects at 12 and 16, category at 20, event at 24, notification object at
/// 32, options at 40 in the second form).
unsafe extern "win64" fn activate_spatial_audio_stream(_this: *mut Object<SpatialClient>, params: *const c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() || params.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer and interface id.
    let asked = unsafe {
        out.write(std::ptr::null_mut());
        guid_at(iid.cast())
    };
    if let Err(hr) = stream_kind(asked) {
        return hr;
    }
    let p = params.cast::<u8>();
    // SAFETY: the caller's 24-byte PROPVARIANT.
    let (kind, size, blob) = unsafe { (p.cast::<u16>().read_unaligned(), p.add(8).cast::<u32>().read_unaligned(), p.add(16).cast::<*const u8>().read_unaligned()) };
    if kind != VT_BLOB || size < PARAMS_BYTES || blob.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the blob's `size` bytes, at least the 40 of the parameters.
    let (format, mask, min, max, category, event, notify, options) = unsafe {
        let u32_at = |o: usize| blob.add(o).cast::<u32>().read_unaligned();
        (
            Format::read(blob.cast::<*const c_void>().read_unaligned()),
            u32_at(8),
            u32_at(12),
            u32_at(16),
            u32_at(20),
            blob.add(24).cast::<usize>().read_unaligned(),
            blob.add(32).cast::<usize>().read_unaligned(),
            (size >= PARAMS_BYTES + 4).then(|| u32_at(40)),
        )
    };
    if mask & !STATIC_TYPES != 0 || min > max {
        return E_INVALIDARG;
    }
    if !object_format(format) {
        if first_time(format!("object format {format:?}")) {
            tracing::info!(format = ?format, "WASAPI: a spatial stream refused: its objects are not 48 kHz float mono");
        }
        return AUDCLNT_E_UNSUPPORTED_FORMAT;
    }
    tracing::info!(static_mask = format_args!("{mask:#x}"), min_dynamic = min, max_dynamic = max, category, event = event != 0,
        notify = notify != 0, ?options, "WASAPI: the title's spatial audio stream");
    let shared = Arc::new(Shared {
        event,
        mask,
        max_dynamic: max,
        unanswered: AtomicU64::new(0),
        state: Mutex::new(State { in_pass: false, objects: Vec::new(), next_id: 1, queue: VecDeque::with_capacity(QUEUED_PASSES * PERIOD_FRAMES * 2), passes: 0 }),
    });
    // SAFETY: as above.
    unsafe { out.write(hand_out(&STREAM, Stream { shared, running: Mutex::new(None) })) };
    S_OK
}

// IAudioFormatEnumerator: the objects' one format.

struct Formats {
    format: WaveFormat,
}

impl Class for Formats {
    const NAME: &'static str = "IAudioFormatEnumerator";
    const IIDS: &'static [u128] = &[IID_IAUDIOFORMATENUMERATOR];
}

#[repr(C)]
struct FormatsMethods {
    unknown: Unknown<Formats>,
    get_count: unsafe extern "win64" fn(*mut Object<Formats>, *mut u32) -> i32,
    get_format: unsafe extern "win64" fn(*mut Object<Formats>, u32, *mut *const WaveFormat) -> i32,
}

static FORMATS: FormatsMethods = FormatsMethods { unknown: Unknown::METHODS, get_count: formats_count, get_format };

unsafe extern "win64" fn formats_count(_this: *mut Object<Formats>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write_unaligned(1) };
    S_OK
}

/// The format stays the enumerator's: the caller reads it while it holds the
/// enumerator, and does not free it.
unsafe extern "win64" fn get_format(this: *mut Object<Formats>, index: u32, out: *mut *const WaveFormat) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    if index != 0 {
        return E_INVALIDARG;
    }
    // SAFETY: one of our enumerators, which owns the format; the caller's out pointer.
    unsafe { out.write(&raw const data(this).format) };
    S_OK
}

// ISpatialAudioObjectRenderStream.

struct Stream {
    shared: Arc<Shared>,
    /// Set while started; dropping it stops the clock's pulls and the
    /// event's signals (and so with the stream's last reference).
    running: Mutex<Option<Running>>,
}

/// What the stream, its objects and the clock share.
struct Shared {
    event: usize,
    /// The static types the stream was activated with.
    mask: u32,
    max_dynamic: u32,
    /// When the oldest event set not yet answered by a Begin was
    /// (`stats::awaiting`), 0 for none.
    unanswered: AtomicU64,
    state: Mutex<State>,
}

struct State {
    in_pass: bool,
    objects: Vec<Entry>,
    next_id: u64,
    /// Mixed passes (stereo float) the clock has not taken yet.
    queue: VecDeque<f32>,
    passes: u64,
}

/// One audio object.
struct Entry {
    id: u64,
    kind: u32,
    samples: Samples,
    /// Given out by `GetBuffer` in this pass.
    written: bool,
    active: bool,
    /// The frames to play in this pass, after `SetEndOfStream`.
    end: Option<u32>,
    position: [f32; 3],
    volume: f32,
}

/// An object's buffer: one pass of mono float, written by the title through
/// the pointer `GetBuffer` gave, between that call and the end of the pass.
struct Samples(*mut f32);

/// One pass, aligned as a cache line (a caller may store with aligned vector
/// instructions).
#[repr(C, align(64))]
struct Pass([f32; PERIOD_FRAMES]);

// SAFETY: the buffer is owned; it is read and cleared only under the
// stream's lock, while no pass of the title's writes it.
unsafe impl Send for Samples {}

impl Samples {
    fn new() -> Samples {
        Samples(Box::into_raw(Box::new(Pass([0.0; PERIOD_FRAMES]))).cast())
    }

    fn get(&self) -> &[f32] {
        // SAFETY: made by `new`: PERIOD_FRAMES floats.
        unsafe { std::slice::from_raw_parts(self.0, PERIOD_FRAMES) }
    }

    fn clear(&mut self) {
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(self.0, 0, PERIOD_FRAMES) };
    }
}

impl Drop for Samples {
    fn drop(&mut self) {
        // SAFETY: made by `new` from a boxed pass.
        drop(unsafe { Box::from_raw(self.0.cast::<Pass>()) });
    }
}

impl State {
    fn dynamic_in_use(&self) -> u32 {
        self.objects.iter().filter(|o| o.active && o.kind == DYNAMIC).count() as u32
    }

    fn entry(&mut self, id: u64) -> Option<&mut Entry> {
        self.objects.iter_mut().find(|o| o.id == id)
    }
}

impl Source for Shared {
    fn period(&self, mix: &mut [f32]) -> usize {
        let mut state = lock(&self.state);
        let take = state.queue.len().min(mix.len());
        for (out, sample) in mix.iter_mut().zip(state.queue.drain(..take)) {
            *out += sample;
        }
        if self.event != 0 {
            stats::awaiting(&self.unanswered);
        }
        self.event
    }
}

impl Class for Stream {
    const NAME: &'static str = "ISpatialAudioObjectRenderStream";
    const IIDS: &'static [u128] = &[IID_ISPATIALAUDIOOBJECTRENDERSTREAMBASE, IID_ISPATIALAUDIOOBJECTRENDERSTREAM];
}

#[repr(C)]
struct StreamMethods {
    unknown: Unknown<Stream>,
    get_available_dynamic_object_count: unsafe extern "win64" fn(*mut Object<Stream>, *mut u32) -> i32,
    get_service: unsafe extern "win64" fn(*mut Object<Stream>, *const GUID, *mut *mut c_void) -> i32,
    start: unsafe extern "win64" fn(*mut Object<Stream>) -> i32,
    stop: unsafe extern "win64" fn(*mut Object<Stream>) -> i32,
    reset: unsafe extern "win64" fn(*mut Object<Stream>) -> i32,
    begin_updating_audio_objects: unsafe extern "win64" fn(*mut Object<Stream>, *mut u32, *mut u32) -> i32,
    end_updating_audio_objects: unsafe extern "win64" fn(*mut Object<Stream>) -> i32,
    activate_spatial_audio_object: unsafe extern "win64" fn(*mut Object<Stream>, u32, *mut *mut c_void) -> i32,
}

static STREAM: StreamMethods = StreamMethods {
    unknown: Unknown::METHODS,
    get_available_dynamic_object_count,
    get_service: stream_service,
    start: stream_start,
    stop: stream_stop,
    reset: stream_reset,
    begin_updating_audio_objects,
    end_updating_audio_objects,
    activate_spatial_audio_object,
};

unsafe extern "win64" fn get_available_dynamic_object_count(this: *mut Object<Stream>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our streams; the caller's out pointer.
    let shared = &unsafe { data(this) }.shared;
    let available = shared.max_dynamic.saturating_sub(lock(&shared.state).dynamic_in_use());
    // SAFETY: as above.
    unsafe { out.write_unaligned(available) };
    S_OK
}

unsafe extern "win64" fn stream_service(_this: *mut Object<Stream>, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer and interface id.
    let asked = unsafe {
        out.write(std::ptr::null_mut());
        guid_at(iid.cast())
    };
    refused(Stream::NAME, "GetService", asked);
    E_NOINTERFACE
}

unsafe extern "win64" fn stream_start(this: *mut Object<Stream>) -> i32 {
    // SAFETY: one of our streams.
    let stream = unsafe { data(this) };
    let mut running = lock(&stream.running);
    if running.is_none() {
        *running = Some(output::start(stream.shared.clone(), stream.shared.event));
    }
    S_OK
}

unsafe extern "win64" fn stream_stop(this: *mut Object<Stream>) -> i32 {
    // SAFETY: one of our streams.
    let stream = unsafe { data(this) };
    let running = lock(&stream.running).take();
    drop(running);
    // A stopped stream's event is not set: no gap to measure across a stop.
    stream.shared.unanswered.store(0, std::sync::atomic::Ordering::Relaxed);
    S_OK
}

unsafe extern "win64" fn stream_reset(this: *mut Object<Stream>) -> i32 {
    // SAFETY: one of our streams.
    let stream = unsafe { data(this) };
    stats::reset(true);
    let running = lock(&stream.running);
    if running.is_some() {
        if first_time("spatial reset while running".into()) {
            tracing::info!("WASAPI: Reset of a running spatial stream accepted (nothing to reset)");
        }
        return S_OK;
    }
    lock(&stream.shared.state).queue.clear();
    S_OK
}

/// `BeginUpdatingAudioObjects(available, frames)`: a pass starts; every
/// object's buffer is cleared.
unsafe extern "win64" fn begin_updating_audio_objects(this: *mut Object<Stream>, available: *mut u32, frames: *mut u32) -> i32 {
    if available.is_null() || frames.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our streams.
    let shared = &unsafe { data(this) }.shared;
    let mut state = lock(&shared.state);
    if state.in_pass {
        return SPTLAUDCLNT_E_OUT_OF_ORDER;
    }
    state.in_pass = true;
    stats::answered(&shared.unanswered);
    for object in &mut state.objects {
        object.samples.clear();
        object.written = false;
    }
    let free = shared.max_dynamic.saturating_sub(state.dynamic_in_use());
    // SAFETY: the caller's out pointers.
    unsafe {
        available.write_unaligned(free);
        frames.write_unaligned(PERIOD_FRAMES as u32);
    }
    S_OK
}

/// `EndUpdatingAudioObjects()`: the pass's buffers are mixed to stereo and
/// queued for the clock; objects at their end of stream go inactive.
unsafe extern "win64" fn end_updating_audio_objects(this: *mut Object<Stream>) -> i32 {
    // SAFETY: one of our streams.
    let shared = &unsafe { data(this) }.shared;
    let mut state = lock(&shared.state);
    if !state.in_pass {
        return SPTLAUDCLNT_E_OUT_OF_ORDER;
    }
    state.in_pass = false;
    let mut pass = [0.0f32; PERIOD_FRAMES * 2];
    for object in state.objects.iter_mut().filter(|o| o.active && o.written) {
        let frames = object.end.map_or(PERIOD_FRAMES, |n| (n as usize).min(PERIOD_FRAMES));
        let (left, right) = output::gains(object.kind, object.position);
        let (left, right) = (left * object.volume, right * object.volume);
        for (out, &sample) in pass.chunks_exact_mut(2).zip(&object.samples.get()[..frames]) {
            out[0] += sample * left;
            out[1] += sample * right;
        }
        if object.end.is_some() {
            object.active = false;
        }
    }
    if state.queue.len() >= QUEUED_PASSES * pass.len() {
        state.queue.drain(..pass.len());
    }
    state.queue.extend(pass);
    state.passes += 1;
    stats::pass();
    if state.passes == 1 {
        tracing::info!(objects = state.objects.len(), "WASAPI: the title's first spatial audio pass");
    }
    S_OK
}

unsafe extern "win64" fn activate_spatial_audio_object(this: *mut Object<Stream>, kind: u32, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer; one of our streams.
    let shared = unsafe {
        out.write(std::ptr::null_mut());
        &data(this).shared
    };
    let mut state = lock(&shared.state);
    if kind == DYNAMIC {
        if state.dynamic_in_use() >= shared.max_dynamic {
            return SPTLAUDCLNT_E_NO_MORE_OBJECTS;
        }
    } else if !is_static(kind) {
        return E_INVALIDARG;
    } else if shared.mask & kind == 0 {
        return SPTLAUDCLNT_E_STATIC_OBJECT_NOT_AVAILABLE;
    } else if state.objects.iter().any(|o| o.active && o.kind == kind) {
        return SPTLAUDCLNT_E_OBJECT_ALREADY_ACTIVE;
    }
    let id = state.next_id;
    state.next_id += 1;
    state.objects.push(Entry {
        id,
        kind,
        samples: Samples::new(),
        written: false,
        active: true,
        end: None,
        position: static_position(kind).unwrap_or([0.0, 0.0, -1.0]),
        volume: 1.0,
    });
    drop(state);
    // SAFETY: as above.
    unsafe { out.write(hand_out(&AUDIO_OBJECT, AudioObject { stream: shared.clone(), id, kind })) };
    S_OK
}

// ISpatialAudioObject.

struct AudioObject {
    stream: Arc<Shared>,
    id: u64,
    kind: u32,
}

impl Drop for AudioObject {
    fn drop(&mut self) {
        lock(&self.stream.state).objects.retain(|o| o.id != self.id);
    }
}

impl Class for AudioObject {
    const NAME: &'static str = "ISpatialAudioObject";
    const IIDS: &'static [u128] = &[IID_ISPATIALAUDIOOBJECTBASE, IID_ISPATIALAUDIOOBJECT];
}

#[repr(C)]
struct ObjectMethods {
    unknown: Unknown<AudioObject>,
    get_buffer: unsafe extern "win64" fn(*mut Object<AudioObject>, *mut *mut u8, *mut u32) -> i32,
    set_end_of_stream: unsafe extern "win64" fn(*mut Object<AudioObject>, u32) -> i32,
    is_active: unsafe extern "win64" fn(*mut Object<AudioObject>, *mut i32) -> i32,
    get_audio_object_type: unsafe extern "win64" fn(*mut Object<AudioObject>, *mut u32) -> i32,
    set_position: unsafe extern "win64" fn(*mut Object<AudioObject>, f32, f32, f32) -> i32,
    set_volume: unsafe extern "win64" fn(*mut Object<AudioObject>, f32) -> i32,
}

static AUDIO_OBJECT: ObjectMethods =
    ObjectMethods { unknown: Unknown::METHODS, get_buffer, set_end_of_stream, is_active, get_audio_object_type, set_position, set_volume };

/// Runs `f` on the object's entry.
fn with_entry(object: &AudioObject, f: impl FnOnce(&mut Entry, bool) -> i32) -> i32 {
    let mut state = lock(&object.stream.state);
    let in_pass = state.in_pass;
    state.entry(object.id).map_or(SPTLAUDCLNT_E_RESOURCES_INVALIDATED, |e| f(e, in_pass))
}

/// `GetBuffer(out, bytes)`: the object's buffer for this pass, one pass of
/// mono float (1920 bytes).
unsafe extern "win64" fn get_buffer(this: *mut Object<AudioObject>, out: *mut *mut u8, bytes: *mut u32) -> i32 {
    if out.is_null() || bytes.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our objects.
    with_entry(unsafe { data(this) }, |entry, in_pass| {
        if !in_pass {
            return SPTLAUDCLNT_E_OUT_OF_ORDER;
        }
        if !entry.active {
            return SPTLAUDCLNT_E_RESOURCES_INVALIDATED;
        }
        entry.written = true;
        // SAFETY: the caller's out pointers; the buffer lives as long as the object.
        unsafe {
            out.write(entry.samples.0.cast());
            bytes.write_unaligned((PERIOD_FRAMES * size_of::<f32>()) as u32);
        }
        S_OK
    })
}

unsafe extern "win64" fn set_end_of_stream(this: *mut Object<AudioObject>, frames: u32) -> i32 {
    // SAFETY: one of our objects.
    with_entry(unsafe { data(this) }, |entry, _| {
        if !entry.active {
            return SPTLAUDCLNT_E_RESOURCES_INVALIDATED;
        }
        entry.end = Some(frames);
        S_OK
    })
}

unsafe extern "win64" fn is_active(this: *mut Object<AudioObject>, out: *mut i32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our objects; the caller's out pointer.
    let active = with_entry(unsafe { data(this) }, |entry, _| i32::from(entry.active));
    // SAFETY: as above.
    unsafe { out.write_unaligned(i32::from(active == 1)) };
    S_OK
}

unsafe extern "win64" fn get_audio_object_type(this: *mut Object<AudioObject>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our objects; the caller's out pointer.
    unsafe { out.write_unaligned(data(this).kind) };
    S_OK
}

/// A dynamic object's place; static objects keep their speaker's.
unsafe extern "win64" fn set_position(this: *mut Object<AudioObject>, x: f32, y: f32, z: f32) -> i32 {
    // SAFETY: one of our objects.
    with_entry(unsafe { data(this) }, |entry, _| {
        if entry.kind == DYNAMIC {
            entry.position = [x, y, z];
        }
        S_OK
    })
}

unsafe extern "win64" fn set_volume(this: *mut Object<AudioObject>, volume: f32) -> i32 {
    if !(0.0..=1.0).contains(&volume) {
        return E_INVALIDARG;
    }
    // SAFETY: one of our objects.
    with_entry(unsafe { data(this) }, |entry, _| {
        entry.volume = volume;
        S_OK
    })
}
