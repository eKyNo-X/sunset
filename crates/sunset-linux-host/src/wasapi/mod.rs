//! WASAPI for the title: one render endpoint, a 48 kHz output that keeps
//! real time (played through SDL3 when a device opens), behind `IMMDeviceEnumerator`, `IMMDevice`, `IAudioClient`
//! and `ISpatialAudioClient`.
//!
//! Why. The pilot's native runs 17 to 21 stayed on the story's loading screen
//! for good: COM had no class at all (`com.rs`), so the title's
//! `CoCreateInstance(CLSID_MMDeviceEnumerator)` failed, its audio output
//! object was left with no output, and one of its methods then returns early
//! without releasing a lock its audio threads wait on. Sunset documents the
//! same freeze on Windows when no playback device exists
//! (`sunset-hle/src/modules/audio/output.rs`, issue #305), and its start
//! check replays what the title needs to succeed (`spatial_stream()` there):
//! the default render endpoint, `IAudioClient`'s mix format, an
//! `ISpatialAudioClient` whose object format enumerator has a format 0 the
//! client supports, then an `ISpatialAudioObjectRenderStream` with static
//! front left and right objects and an event. Every step has to succeed, or
//! the title is back to no output.
//!
//! What the title gets here:
//! - one active render endpoint, the default for every role (`E_NOTFOUND` for
//!   capture, as a PC without a microphone answers), with an id shaped as
//!   Windows shapes one and a read-only property store (friendly name, form
//!   factor, speakers, device format; the friendly name is a string, as on
//!   every Windows endpoint);
//! - a mix format of 48 kHz 32-bit float stereo (`WAVEFORMATEXTENSIBLE`). Two
//!   channels on purpose: the title picks its speaker layout from the count,
//!   and stereo is what the output plays (through SDL3);
//! - spatial audio objects in 48 kHz mono float, as Windows reports them,
//!   static ones of the stream's mask and no dynamic ones
//!   (`GetMaxDynamicObjectCount` is 0, as on Windows with spatial sound off);
//! - plain `IAudioClient` streams in shared mode (event-driven or polled) at
//!   48 kHz, PCM or float, with `IAudioRenderClient` and `IAudioClock`.
//!
//! The clock (`output.rs`): one thread of ours runs a 10 ms period (480
//! frames) on the monotonic clock for every running stream at once, hands the
//! period's 48 kHz stereo mix to `device::sink` and sets each stream's event
//! with sunset-linux-rt's `SetEvent` (title events are its table handles, never
//! eventfds). `device.rs` queues the mix for SDL3 (`crate::audio`, the
//! output XAudio2 also plays through) without ever making the clock wait,
//! or drops it when no device opens; `stats.rs` counts the title's passes,
//! events, `Reset` calls and late answers.
//!
//! Only the title gets these objects: their tables are `extern "win64"`, as
//! sunset-linux-gfx's title objects are (`sunset-linux-gfx/src/guest.rs`), and `com.rs`
//! serves the class from the title's `CoCreateInstance` entry only. Sunset's
//! own audio code (System V: `audio/output.rs`, `audio/capture.rs`, the
//! controller haptics) keeps getting `REGDB_E_CLASSNOTREG`: one convention's
//! table called with the other's cost runs 4 to 9.
//!
//! Every slot of every table is a real function. An interface asked for and
//! not served (`QueryInterface`, `IMMDevice::Activate`, `GetService`) is
//! logged once with its IID, so the next stall says what it wanted.
//!
//! shortcut: no exclusive mode, no loopback, no capture endpoint; shared
//! streams at 48 kHz only (no sample-rate conversion); no volume or session
//! interfaces; endpoint notifications are accepted and never sent (the device
//! never changes).

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use windows_sys::core::GUID;

mod client;
mod device;
mod endpoint;
mod output;
mod spatial;
mod stats;

// HRESULTs.
const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;
const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`: no device of that kind or id.
const E_NOTFOUND: i32 = 0x8007_0490_u32 as i32;
const STG_E_ACCESSDENIED: i32 = 0x8003_0005_u32 as i32;
const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110_u32 as i32;
const AUDCLNT_E_NOT_INITIALIZED: i32 = 0x8889_0001_u32 as i32;
const AUDCLNT_E_ALREADY_INITIALIZED: i32 = 0x8889_0002_u32 as i32;
const AUDCLNT_E_WRONG_ENDPOINT_TYPE: i32 = 0x8889_0003_u32 as i32;
const AUDCLNT_E_NOT_STOPPED: i32 = 0x8889_0005_u32 as i32;
const AUDCLNT_E_BUFFER_TOO_LARGE: i32 = 0x8889_0006_u32 as i32;
const AUDCLNT_E_OUT_OF_ORDER: i32 = 0x8889_0007_u32 as i32;
const AUDCLNT_E_UNSUPPORTED_FORMAT: i32 = 0x8889_0008_u32 as i32;
const AUDCLNT_E_INVALID_SIZE: i32 = 0x8889_0009_u32 as i32;
const AUDCLNT_E_BUFFER_OPERATION_PENDING: i32 = 0x8889_000B_u32 as i32;
const AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED: i32 = 0x8889_000E_u32 as i32;
const AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED: i32 = 0x8889_0011_u32 as i32;
const AUDCLNT_E_EVENTHANDLE_NOT_SET: i32 = 0x8889_0014_u32 as i32;
const SPTLAUDCLNT_E_OUT_OF_ORDER: i32 = 0x8889_0101_u32 as i32;
const SPTLAUDCLNT_E_RESOURCES_INVALIDATED: i32 = 0x8889_0102_u32 as i32;
const SPTLAUDCLNT_E_NO_MORE_OBJECTS: i32 = 0x8889_0103_u32 as i32;
const SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE: i32 = 0x8889_0107_u32 as i32;
const SPTLAUDCLNT_E_STATIC_OBJECT_NOT_AVAILABLE: i32 = 0x8889_010B_u32 as i32;
const SPTLAUDCLNT_E_OBJECT_ALREADY_ACTIVE: i32 = 0x8889_010C_u32 as i32;

// Class and interface ids, as `GUID::from_u128` takes them.
const CLSID_MM_DEVICE_ENUMERATOR: u128 = 0xBCDE0395_E52F_467C_8E3D_C4579291692E;
const IID_IUNKNOWN: u128 = 0x00000000_0000_0000_C000_000000000046;
const IID_IMMDEVICEENUMERATOR: u128 = 0xA95664D2_9614_4F35_A746_DE8DB63617E6;
const IID_IMMDEVICECOLLECTION: u128 = 0x0BD7A1BE_7A1A_44DB_8397_CC5392387B5E;
const IID_IMMDEVICE: u128 = 0xD666063F_1587_4E43_81F1_B948E807363F;
const IID_IMMENDPOINT: u128 = 0x1BE09788_6894_4089_8586_9A2A6C265AC5;
const IID_IPROPERTYSTORE: u128 = 0x886D8EEB_8CF2_4446_8D02_CDBA1DBDCF99;
const IID_IAUDIOCLIENT: u128 = 0x1CB9AD4C_DBFA_4C32_B178_C2F568A703B2;
const IID_IAUDIOCLIENT2: u128 = 0x726778CD_F60A_4EDA_82DE_E47610CD78AA;
const IID_IAUDIOCLIENT3: u128 = 0x7ED4EE07_8E67_4CD4_8C1A_2B7A5987AD42;
const IID_IAUDIORENDERCLIENT: u128 = 0xF294ACFC_3146_4483_A7BF_ADDCA7C260E2;
const IID_IAUDIOCAPTURECLIENT: u128 = 0xC8ADBD64_E71E_48A0_A4DE_185C395CD317;
const IID_IAUDIOCLOCK: u128 = 0xCD63314F_3FBA_4A1B_812C_EF96358728E7;
const IID_ISIMPLEAUDIOVOLUME: u128 = 0x87CE5498_68D6_44E5_9215_6DA47EF883D8;
const IID_IAUDIOSTREAMVOLUME: u128 = 0x93014887_242D_4068_8A15_CF5E93B90FE3;
const IID_ISPATIALAUDIOCLIENT: u128 = 0xBBF8E066_AAAA_49BE_9A4D_FD2A858EA27F;
const IID_ISPATIALAUDIOCLIENT2: u128 = 0xCAABE452_A66A_4BEE_A93E_E320463F6A53;
const IID_IAUDIOFORMATENUMERATOR: u128 = 0xDCDAA858_895A_4A22_A5EB_67BDA506096D;
const IID_ISPATIALAUDIOOBJECTRENDERSTREAMBASE: u128 = 0xFEAAF403_C1D8_450D_AA05_E0CCEE7502A8;
const IID_ISPATIALAUDIOOBJECTRENDERSTREAM: u128 = 0xBAB5F473_B423_477B_85F5_B5A332A04153;
const IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORHRTF: u128 = 0xE08DEEF9_5363_406E_9FDC_080EE247BBE0;
const IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORMETADATA: u128 = 0xBBC9C907_48D5_4A2E_A0C7_F7F0D67C1FB1;
const IID_ISPATIALAUDIOOBJECTBASE: u128 = 0xCCE0B8F2_8D4D_4EFB_A8CF_3D6ECF1C30E0;
const IID_ISPATIALAUDIOOBJECT: u128 = 0xDDE28967_521B_46E5_8F00_BD6F2BC8AB1D;
const IID_IAUDIOENDPOINTVOLUME: u128 = 0x5CDF2C82_841E_4546_9722_0CF74078229A;
const IID_IAUDIOMETERINFORMATION: u128 = 0xC02216F6_8C67_4B5B_9D00_D008E73E0064;
const IID_IAUDIOSESSIONMANAGER: u128 = 0xBFA971F1_4D5E_40BB_935E_967039BFBEE4;
const IID_IAUDIOSESSIONMANAGER2: u128 = 0x77AA99A0_1BD6_484F_8BC7_2C654C9A9B6F;

/// The output's rate, the console's mixing rate.
const RATE: u32 = 48_000;
/// One period: 10 ms, Windows' shared-mode engine period.
const PERIOD_FRAMES: usize = (RATE / 100) as usize;
/// The period in `REFERENCE_TIME` (100 ns units).
const PERIOD_HNS: i64 = 100_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The GUID at `p` as `GUID::from_u128` takes it, `None` for null.
unsafe fn guid_at(p: *const c_void) -> Option<u128> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller's GUID, possibly unaligned.
    let g = unsafe { p.cast::<GUID>().read_unaligned() };
    Some(u128::from(g.data1) << 96 | u128::from(g.data2) << 80 | u128::from(g.data3) << 64 | u128::from(u64::from_be_bytes(g.data4)))
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`, or `null`.
fn guid_text(id: Option<u128>) -> String {
    id.map_or_else(|| "null".to_owned(), |id| crate::com::guid_text(&GUID::from_u128(id)))
}

/// The name of an interface this module knows of, for the logs.
fn interface_name(id: Option<u128>) -> &'static str {
    match id {
        Some(IID_IUNKNOWN) => "IUnknown",
        Some(IID_IMMENDPOINT) => "IMMEndpoint",
        Some(IID_IAUDIOCLIENT) => "IAudioClient",
        Some(IID_IAUDIOCLIENT2) => "IAudioClient2",
        Some(IID_IAUDIOCLIENT3) => "IAudioClient3",
        Some(IID_IAUDIOCAPTURECLIENT) => "IAudioCaptureClient",
        Some(IID_ISIMPLEAUDIOVOLUME) => "ISimpleAudioVolume",
        Some(IID_IAUDIOSTREAMVOLUME) => "IAudioStreamVolume",
        Some(IID_ISPATIALAUDIOCLIENT) => "ISpatialAudioClient",
        Some(IID_ISPATIALAUDIOCLIENT2) => "ISpatialAudioClient2",
        Some(IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORHRTF) => "ISpatialAudioObjectRenderStreamForHrtf",
        Some(IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORMETADATA) => "ISpatialAudioObjectRenderStreamForMetadata",
        Some(IID_IAUDIOENDPOINTVOLUME) => "IAudioEndpointVolume",
        Some(IID_IAUDIOMETERINFORMATION) => "IAudioMeterInformation",
        Some(IID_IAUDIOSESSIONMANAGER) => "IAudioSessionManager",
        Some(IID_IAUDIOSESSIONMANAGER2) => "IAudioSessionManager2",
        _ => "",
    }
}

/// True the first time `what` is said: each kind of refusal is logged once.
fn first_time(what: String) -> bool {
    static SAID: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    lock(&SAID).insert(what)
}

/// Logs, once per object and way of asking, an interface asked for and not
/// served.
fn refused(object: &'static str, asked_with: &'static str, id: Option<u128>) {
    let iid = guid_text(id);
    if first_time(format!("{object} {asked_with} {iid}")) {
        tracing::info!(object, asked_with, %iid, name = interface_name(id), "WASAPI: an interface asked for and not served");
    }
}

/// Task memory: `CoTaskMemAlloc`'s allocator (`malloc`), which the title
/// frees with `CoTaskMemFree` or `PropVariantClear`.
fn task_memory(bytes: usize) -> *mut u8 {
    // SAFETY: a plain allocation.
    unsafe { libc::malloc(bytes.max(1)).cast() }
}

/// `text` as a NUL-terminated wide string in task memory (null if none).
fn task_string(text: &str) -> *mut u16 {
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let p = task_memory(units.len() * 2).cast::<u16>();
    if !p.is_null() {
        // SAFETY: a fresh block of `units.len()` units.
        unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len()) };
    }
    p
}

// Formats.

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: u128 = 0x00000001_0000_0010_8000_00AA00389B71;
const SUBTYPE_IEEE_FLOAT: u128 = 0x00000003_0000_0010_8000_00AA00389B71;
/// `SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT`.
const STEREO_MASK: u32 = 0x3;
/// `SPEAKER_FRONT_CENTER`: a mono object's mask, as Windows gives it.
const MONO_MASK: u32 = 0x4;

/// A stream's sample format, as a `WAVEFORMATEX` or `WAVEFORMATEXTENSIBLE`
/// says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    rate: u32,
    channels: u16,
    bits: u16,
    float: bool,
    /// The speaker mask; 0 when the format gives none.
    mask: u32,
}

/// `WAVEFORMATEXTENSIBLE`, as handed to the title.
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct WaveFormat {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes_per_second: u32,
    block: u16,
    bits: u16,
    extra: u16,
    valid_bits: u16,
    mask: u32,
    subtype: GUID,
}

const _: () = assert!(size_of::<WaveFormat>() == 40);

impl Format {
    /// The endpoint's mix format: 48 kHz 32-bit float stereo.
    const MIX: Format = Format { rate: RATE, channels: 2, bits: 32, float: true, mask: STEREO_MASK };
    /// A spatial audio object's: 48 kHz 32-bit float mono.
    const OBJECT: Format = Format { rate: RATE, channels: 1, bits: 32, float: true, mask: MONO_MASK };

    /// Bytes per frame.
    const fn block(&self) -> usize {
        self.channels as usize * (self.bits / 8) as usize
    }

    /// The caller's format: `None` for null, for a tag other than PCM, IEEE
    /// float or extensible with one of those subtypes, or for sizes that do
    /// not add up.
    unsafe fn read(p: *const c_void) -> Option<Format> {
        if p.is_null() {
            return None;
        }
        let b = p.cast::<u8>();
        // SAFETY: the caller's WAVEFORMATEX (18 bytes); its extensible part
        // only when the tag and the extra size say it is there.
        let (tag, channels, rate, block, bits, extra) = unsafe {
            let u16_at = |o: usize| b.add(o).cast::<u16>().read_unaligned();
            (u16_at(0), u16_at(2), b.add(4).cast::<u32>().read_unaligned(), u16_at(12), u16_at(14), u16_at(16))
        };
        let (float, mask) = match tag {
            WAVE_FORMAT_PCM => (false, 0),
            WAVE_FORMAT_IEEE_FLOAT => (true, 0),
            WAVE_FORMAT_EXTENSIBLE if extra >= 22 => {
                // SAFETY: as above: 22 more bytes, the mask at 20 and the subtype at 24.
                let (mask, subtype) = unsafe { (b.add(20).cast::<u32>().read_unaligned(), guid_at(b.add(24).cast())) };
                match subtype {
                    Some(SUBTYPE_PCM) => (false, mask),
                    Some(SUBTYPE_IEEE_FLOAT) => (true, mask),
                    _ => return None,
                }
            }
            _ => return None,
        };
        let format = Format { rate, channels, bits, float, mask };
        let sized = if float { bits == 32 } else { matches!(bits, 8 | 16 | 24 | 32) };
        (sized && (1..=8).contains(&channels) && rate > 0 && usize::from(block) == format.block()).then_some(format)
    }

    const fn wave_format(&self) -> WaveFormat {
        let block = self.block() as u16;
        WaveFormat {
            tag: WAVE_FORMAT_EXTENSIBLE,
            channels: self.channels,
            rate: self.rate,
            bytes_per_second: self.rate * block as u32,
            block,
            bits: self.bits,
            extra: 22,
            valid_bits: self.bits,
            mask: self.mask,
            subtype: GUID::from_u128(if self.float { SUBTYPE_IEEE_FLOAT } else { SUBTYPE_PCM }),
        }
    }

    /// The format as a `WAVEFORMATEXTENSIBLE` in task memory, which the
    /// caller frees with `CoTaskMemFree` (null if out of memory).
    fn in_task_memory(&self) -> *mut c_void {
        let p = task_memory(size_of::<WaveFormat>()).cast::<WaveFormat>();
        if !p.is_null() {
            // SAFETY: a fresh block of the structure's size.
            unsafe { p.write_unaligned(self.wave_format()) };
        }
        p.cast()
    }
}

// Our COM objects, win64 throughout (sunset-linux-gfx/src/guest.rs's shape).

/// One of our COM objects as the title holds it: its method table
/// (IUnknown's three methods, then its interface's, every one `extern
/// "win64"`), its references and its data.
#[repr(C)]
struct Object<T> {
    table: *const c_void,
    refs: AtomicU32,
    data: T,
}

/// What a kind of object answers to.
trait Class: Sized + 'static {
    /// Its interface, for the logs.
    const NAME: &'static str;
    /// The interfaces `QueryInterface` answers besides IUnknown: its own and
    /// the ones it derives from.
    const IIDS: &'static [u128];
}

/// IUnknown's methods, the first three slots of every table.
#[repr(C)]
struct Unknown<T> {
    query_interface: unsafe extern "win64" fn(*mut Object<T>, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "win64" fn(*mut Object<T>) -> u32,
    release: unsafe extern "win64" fn(*mut Object<T>) -> u32,
}

impl<T: Class> Unknown<T> {
    const METHODS: Self = Unknown { query_interface: query_interface::<T>, add_ref: add_ref::<T>, release: release::<T> };
}

/// A new object with one reference, for the title. `table` is the class's
/// method table, which starts with [`Unknown::METHODS`].
fn hand_out<T: Class, M>(table: &'static M, data: T) -> *mut c_void {
    Box::into_raw(Box::new(Object { table: (table as *const M).cast::<c_void>(), refs: AtomicU32::new(1), data })).cast()
}

unsafe extern "win64" fn query_interface<T: Class>(this: *mut Object<T>, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's interface id (null is answered).
    let asked = unsafe { guid_at(iid.cast()) };
    if asked.is_some_and(|id| id == IID_IUNKNOWN || T::IIDS.contains(&id)) {
        // SAFETY: `this` is one of our live objects; the caller's out pointer.
        unsafe {
            add_ref(this);
            out.write(this.cast());
        }
        return S_OK;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    refused(T::NAME, "QueryInterface", asked);
    E_NOINTERFACE
}

unsafe extern "win64" fn add_ref<T>(this: *mut Object<T>) -> u32 {
    // SAFETY: `this` is one of our live objects.
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "win64" fn release<T>(this: *mut Object<T>) -> u32 {
    // SAFETY: `this` is one of our live objects; the last reference drops it
    // (and what it owns: a stream's clock stops with it).
    unsafe {
        let before = (*this).refs.fetch_sub(1, Ordering::AcqRel);
        if before == 1 {
            drop(Box::from_raw(this));
        }
        before.wrapping_sub(1)
    }
}

/// The data of one of our live objects.
unsafe fn data<'a, T>(this: *mut Object<T>) -> &'a T {
    // SAFETY: as the caller says; objects live until their last release.
    unsafe { &(*this).data }
}

/// `QueryInterface` and `Release` of any of our objects, through its table
/// as the title calls them.
unsafe fn query(object: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: one of our live objects; slot 0 of every table is QueryInterface.
    unsafe {
        let table = object.cast::<*const Unknown<()>>().read();
        ((*table).query_interface)(object.cast(), iid, out)
    }
}

unsafe fn release_object(object: *mut c_void) -> u32 {
    // SAFETY: one of our live objects; slot 2 of every table is Release.
    unsafe {
        let table = object.cast::<*const Unknown<()>>().read();
        ((*table).release)(object.cast())
    }
}

/// Whether `class` is the class the title's `CoCreateInstance` gets from
/// here (`CLSID_MMDeviceEnumerator`).
pub(crate) unsafe fn serves(class: *const GUID) -> bool {
    // SAFETY: the caller's class id, null or a GUID.
    unsafe { guid_at(class.cast()) == Some(CLSID_MM_DEVICE_ENUMERATOR) }
}

/// `CoCreateInstance(CLSID_MMDeviceEnumerator, outer, _, iid, out)` for the
/// title: a new device enumerator, as the interface `iid` asks.
pub(crate) unsafe fn create(outer: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    if first_time("enumerator".into()) {
        tracing::info!("WASAPI: the title's audio device enumerator: one render endpoint, a 48 kHz output");
    }
    let enumerator = endpoint::enumerator();
    // SAFETY: a live enumerator of ours; the caller's interface id and out
    // pointer. The creation reference goes; what the query took stays.
    unsafe {
        let hr = query(enumerator, iid, out);
        release_object(enumerator);
        hr
    }
}

#[cfg(test)]
mod tests;
