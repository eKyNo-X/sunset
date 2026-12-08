//! The title's calls, through the objects' win64 tables.

use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use super::output::events;
use super::*;

/// Slot `n` of a COM object's table, to call the way the title calls it.
fn slot<F: Copy>(object: *mut c_void, n: usize) -> F {
    assert!(!object.is_null());
    assert_eq!(size_of::<F>(), size_of::<usize>());
    // SAFETY: a live object of ours whose table has slot `n`, of type `F`.
    unsafe { std::mem::transmute_copy(&*(*(object as *const *const usize)).add(n)) }
}

type Query = unsafe extern "win64" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type Count = unsafe extern "win64" fn(*mut c_void) -> u32;
type Call = unsafe extern "win64" fn(*mut c_void) -> i32;
type OutObject = unsafe extern "win64" fn(*mut c_void, *mut *mut c_void) -> i32;
type OutU32 = unsafe extern "win64" fn(*mut c_void, *mut u32) -> i32;
type OutI64 = unsafe extern "win64" fn(*mut c_void, *mut i64) -> i32;
type InPointer = unsafe extern "win64" fn(*mut c_void, *const c_void) -> i32;
type ByIid = unsafe extern "win64" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type TwoU32 = unsafe extern "win64" fn(*mut c_void, *mut u32, *mut u32) -> i32;
type Flow = unsafe extern "win64" fn(*mut c_void, i32, u32, *mut *mut c_void) -> i32;
type DefaultEndpoint = unsafe extern "win64" fn(*mut c_void, i32, i32, *mut *mut c_void) -> i32;
type ById = unsafe extern "win64" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32;
type Item = unsafe extern "win64" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
type Activate = unsafe extern "win64" fn(*mut c_void, *const GUID, u32, *const c_void, *mut *mut c_void) -> i32;
type OpenStore = unsafe extern "win64" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
type GetId = unsafe extern "win64" fn(*mut c_void, *mut *mut u16) -> i32;
type GetValue = unsafe extern "win64" fn(*mut c_void, *const [u8; 20], *mut [u64; 3]) -> i32;
type Initialize = unsafe extern "win64" fn(*mut c_void, i32, u32, i64, i64, *const c_void, *const GUID) -> i32;
type FormatQuestion = unsafe extern "win64" fn(*mut c_void, i32, *const c_void, *mut *mut c_void) -> i32;
type Periods = unsafe extern "win64" fn(*mut c_void, *mut i64, *mut i64) -> i32;
type GetBuffer = unsafe extern "win64" fn(*mut c_void, u32, *mut *mut u8) -> i32;
type ReleaseBuffer = unsafe extern "win64" fn(*mut c_void, u32, u32) -> i32;
type Position = unsafe extern "win64" fn(*mut c_void, *mut u64, *mut u64) -> i32;
type Frequency = unsafe extern "win64" fn(*mut c_void, *mut u64) -> i32;
type GetFormat = unsafe extern "win64" fn(*mut c_void, u32, *mut *const c_void) -> i32;
type StreamActivate = unsafe extern "win64" fn(*mut c_void, *const c_void, *const GUID, *mut *mut c_void) -> i32;
type ObjectActivate = unsafe extern "win64" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
type ObjectBuffer = unsafe extern "win64" fn(*mut c_void, *mut *mut u8, *mut u32) -> i32;
type EndOfStream = unsafe extern "win64" fn(*mut c_void, u32) -> i32;
type IsActive = unsafe extern "win64" fn(*mut c_void, *mut i32) -> i32;
type StaticPosition = unsafe extern "win64" fn(*mut c_void, u32, *mut f32, *mut f32, *mut f32) -> i32;

fn guid(id: u128) -> GUID {
    GUID::from_u128(id)
}

fn release(object: *mut c_void) -> u32 {
    // SAFETY: Release of a live object of ours.
    unsafe { slot::<Count>(object, 2)(object) }
}

fn query(object: *mut c_void, iid: u128) -> (i32, *mut c_void) {
    let mut out = std::ptr::dangling_mut();
    // SAFETY: QueryInterface of a live object of ours, with local pointers.
    let hr = unsafe { slot::<Query>(object, 0)(object, &guid(iid), &mut out) };
    (hr, out)
}

/// `CoCreateInstance(CLSID_MMDeviceEnumerator)` through the title's entry.
fn enumerator() -> *mut c_void {
    let mut out = null_mut();
    // SAFETY: the title's entry, with local pointers.
    let hr = unsafe {
        crate::com::CoCreateInstance::title(&guid(CLSID_MM_DEVICE_ENUMERATOR), null_mut(), 0x17, &guid(IID_IMMDEVICEENUMERATOR), &mut out)
    };
    assert_eq!(hr, S_OK);
    out
}

/// `GetDefaultAudioEndpoint(eRender, eConsole)`.
fn default_device(enumerator: *mut c_void) -> *mut c_void {
    let mut device = null_mut();
    // SAFETY: as the title calls it.
    assert_eq!(unsafe { slot::<DefaultEndpoint>(enumerator, 4)(enumerator, 0, 0, &mut device) }, S_OK);
    device
}

fn activate(device: *mut c_void, iid: u128) -> (i32, *mut c_void) {
    let mut out = std::ptr::dangling_mut();
    // SAFETY: IMMDevice::Activate as the title calls it.
    let hr = unsafe { slot::<Activate>(device, 3)(device, &guid(iid), 1, null(), &mut out) };
    (hr, out)
}

/// What a `WAVEFORMATEX(TENSIBLE)` the code under test wrote says.
fn read_format(p: *const c_void) -> Format {
    // SAFETY: a format of ours.
    unsafe { Format::read(p) }.unwrap()
}

/// `SpatialAudioObjectRenderStreamActivationParams`, as the title fills it.
#[repr(C, packed)]
struct Params {
    format: *const c_void,
    mask: u32,
    min: u32,
    max: u32,
    category: u32,
    event: usize,
    notify: usize,
}

const _: () = assert!(size_of::<Params>() == 40);

/// `ActivateSpatialAudioStream` with a `VT_BLOB` of `params`, as the title
/// and Sunset's start check call it.
fn activate_stream(spatial: *mut c_void, params: &Params, iid: u128) -> (i32, *mut c_void) {
    let variant: [u64; 3] = [65, size_of::<Params>() as u64, (params as *const Params) as u64];
    let mut out = std::ptr::dangling_mut();
    // SAFETY: as the title calls it; the blob outlives the call.
    let hr = unsafe { slot::<StreamActivate>(spatial, 10)(spatial, variant.as_ptr().cast(), &guid(iid), &mut out) };
    (hr, out)
}

fn median_interval(times: &[Instant]) -> Duration {
    let mut gaps: Vec<Duration> = times.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort();
    gaps[gaps.len() / 2]
}

/// The title's sequence (Sunset's `spatial_stream()` start check, then the
/// passes): the enumerator, a notification client, the render endpoints,
/// the default endpoint and its id, the mix format, the spatial client and
/// its format 0, the stream with static front left and right and an event,
/// then passes paced by the event, every 10 ms.
#[test]
fn the_title_s_spatial_stream_runs_on_a_10_ms_clock() {
    let e = enumerator();
    let mut collection = null_mut();
    let mut count = 0;
    let mut first = null_mut();
    // SAFETY: the enumerator's and the collection's methods as the title calls them.
    unsafe {
        assert_eq!(slot::<InPointer>(e, 6)(e, std::ptr::dangling()), S_OK, "RegisterEndpointNotificationCallback");
        assert_eq!(slot::<Flow>(e, 3)(e, 0, 1, &mut collection), S_OK);
        assert_eq!(slot::<OutU32>(collection, 3)(collection, &mut count), S_OK);
        assert_eq!(count, 1, "one active render endpoint");
        assert_eq!(slot::<Item>(collection, 4)(collection, 0, &mut first), S_OK);
    }
    assert_eq!((release(first), release(collection)), (0, 0));

    let device = default_device(e);
    let mut id = null_mut();
    // SAFETY: GetId; the string is task memory, freed as the title frees it.
    unsafe {
        assert_eq!(slot::<GetId>(device, 5)(device, &mut id), S_OK);
        assert_eq!(crate::wide_string(id).unwrap(), endpoint::DEVICE_ID);
        crate::com::CoTaskMemFree(id.cast());
    }

    let (hr, client) = activate(device, IID_IAUDIOCLIENT);
    assert_eq!(hr, S_OK);
    let mut mix = null_mut();
    // SAFETY: GetMixFormat (+0x40), freed with CoTaskMemFree as the title does.
    unsafe {
        assert_eq!(slot::<OutObject>(client, 8)(client, &mut mix), S_OK);
        let p = mix.cast::<u8>();
        assert_eq!(p.cast::<u16>().read_unaligned(), WAVE_FORMAT_EXTENSIBLE);
        assert_eq!(p.add(2).cast::<u16>().read_unaligned(), 2, "two channels: the title's stereo layout");
        assert_eq!(read_format(mix), Format::MIX);
        crate::com::CoTaskMemFree(mix);
    }
    assert_eq!(release(client), 0);

    let (hr, spatial) = activate(device, IID_ISPATIALAUDIOCLIENT);
    assert_eq!(hr, S_OK);
    let mut formats = null_mut();
    let mut format = null();
    // SAFETY: the spatial client's and the enumerator's methods as the title calls them.
    unsafe {
        assert_eq!(slot::<OutObject>(spatial, 6)(spatial, &mut formats), S_OK);
        assert_eq!(slot::<OutU32>(formats, 3)(formats, &mut count), S_OK);
        assert_eq!(count, 1);
        assert_eq!(slot::<GetFormat>(formats, 4)(formats, 0, &mut format), S_OK);
        assert_eq!(read_format(format), Format::OBJECT);
        assert_eq!(slot::<InPointer>(spatial, 8)(spatial, format), S_OK, "IsAudioObjectFormatSupported");
    }

    let (handle, event) = events::new();
    let params = Params { format, mask: 0x6, min: 0, max: 0, category: 6, event: handle, notify: 0 };
    let (hr, stream) = activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAM);
    assert_eq!(hr, S_OK, "exactly S_OK");
    // SAFETY: Start.
    assert_eq!(unsafe { slot::<Call>(stream, 5)(stream) }, S_OK);

    let mut objects = Vec::new();
    for pass in 0..12 {
        assert!(event.wait(Duration::from_millis(500)), "the event comes (pass {pass})");
        let (mut available, mut frames) = (u32::MAX, 0);
        // SAFETY: a pass as the title runs it: Begin, the objects the first
        // time, each object's buffer filled, End.
        unsafe {
            assert_eq!(slot::<TwoU32>(stream, 8)(stream, &mut available, &mut frames), S_OK);
            assert_eq!((available, frames), (0, 480));
            if objects.is_empty() {
                for kind in [0x2, 0x4] {
                    let mut object = null_mut();
                    assert_eq!(slot::<ObjectActivate>(stream, 10)(stream, kind, &mut object), S_OK);
                    objects.push(object);
                }
            }
            for (i, &object) in objects.iter().enumerate() {
                let (mut buffer, mut bytes) = (null_mut(), 0);
                assert_eq!(slot::<ObjectBuffer>(object, 3)(object, &mut buffer, &mut bytes), S_OK);
                assert_eq!(bytes, 480 * 4);
                assert_eq!(buffer as usize % 64, 0, "aligned for vector stores");
                let samples = std::slice::from_raw_parts_mut(buffer.cast::<f32>(), 480);
                assert!(samples.iter().all(|&s| s == 0.0), "a pass starts silent");
                samples.fill(if i == 0 { 0.25 } else { -0.5 });
            }
            assert_eq!(slot::<Call>(stream, 9)(stream), S_OK);
        }
    }
    let times = event.times();
    let interval = median_interval(&times[1..]);
    let span = times[times.len() - 1] - times[1];
    eprintln!("spatial stream: {} events, median period {interval:?}, {span:?} from the first tick to the last", times.len());
    assert!((Duration::from_millis(7)..=Duration::from_millis(14)).contains(&interval), "a period of {interval:?}");
    assert!(span >= Duration::from_millis(90), "{span:?}");

    // Stopped and released: the event is never set again.
    // SAFETY: Stop.
    assert_eq!(unsafe { slot::<Call>(stream, 6)(stream) }, S_OK);
    let set = event.times().len();
    for object in objects {
        assert_eq!(release(object), 0);
    }
    assert_eq!(release(stream), 0);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(event.times().len(), set);

    assert_eq!((release(formats), release(spatial), release(device)), (0, 0, 0));
    // SAFETY: UnregisterEndpointNotificationCallback, as the title's clean-up calls it.
    assert_eq!(unsafe { slot::<InPointer>(e, 7)(e, std::ptr::dangling()) }, S_OK);
    assert_eq!(release(e), 0);
}

/// A plain stream: shared, event-driven, in the mix format; the clock takes
/// 480 frames a period from what the render client committed.
#[test]
fn the_plain_audio_client_path_runs_event_driven() {
    let e = enumerator();
    let device = default_device(e);
    let (hr, c) = activate(device, IID_IAUDIOCLIENT);
    assert_eq!(hr, S_OK);
    let (handle, event) = events::new();
    let mut frames = 0;
    let mut out = null_mut();
    // SAFETY: the client's methods as a WASAPI client calls them, with local pointers.
    unsafe {
        assert_eq!(slot::<OutU32>(c, 4)(c, &mut frames), AUDCLNT_E_NOT_INITIALIZED);
        assert_eq!(slot::<Call>(c, 10)(c), AUDCLNT_E_NOT_INITIALIZED);
        assert_eq!(slot::<ByIid>(c, 14)(c, &guid(IID_IAUDIORENDERCLIENT), &mut out), AUDCLNT_E_NOT_INITIALIZED);
        assert_eq!(slot::<InPointer>(c, 13)(c, handle as *const c_void), AUDCLNT_E_NOT_INITIALIZED);

        let mut mix = null_mut();
        assert_eq!(slot::<OutObject>(c, 8)(c, &mut mix), S_OK);
        let mut closest = std::ptr::dangling_mut();
        assert_eq!(slot::<FormatQuestion>(c, 7)(c, 0, mix, &mut closest), S_OK);
        assert!(closest.is_null());
        let cd_rate = Format { rate: 44_100, ..Format::MIX }.in_task_memory();
        assert_eq!(slot::<FormatQuestion>(c, 7)(c, 0, cd_rate, &mut closest), S_FALSE);
        assert_eq!(read_format(closest), Format::MIX);
        crate::com::CoTaskMemFree(closest);
        assert_eq!(slot::<FormatQuestion>(c, 7)(c, 1, mix, null_mut()), AUDCLNT_E_UNSUPPORTED_FORMAT);
        let (mut default, mut minimum) = (0, 0);
        assert_eq!(slot::<Periods>(c, 9)(c, &mut default, &mut minimum), S_OK);
        assert_eq!((default, minimum), (100_000, 100_000));

        let init = slot::<Initialize>(c, 3);
        assert_eq!(init(c, 0, 0x0004_0000, 0, 0, cd_rate, null()), AUDCLNT_E_UNSUPPORTED_FORMAT);
        assert_eq!(init(c, 1, 0x0004_0000, 0, 0, mix, null()), AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED);
        assert_eq!(init(c, 0, 0x0004_0000, 0, 0, mix, null()), S_OK);
        assert_eq!(init(c, 0, 0x0004_0000, 0, 0, mix, null()), AUDCLNT_E_ALREADY_INITIALIZED);
        crate::com::CoTaskMemFree(cd_rate);
        crate::com::CoTaskMemFree(mix);

        assert_eq!(slot::<OutU32>(c, 4)(c, &mut frames), S_OK);
        assert!(frames >= 960, "{frames}");
        let mut latency = 0;
        assert_eq!(slot::<OutI64>(c, 5)(c, &mut latency), S_OK);
        assert_eq!(latency, 100_000);
        assert_eq!(slot::<Call>(c, 10)(c), AUDCLNT_E_EVENTHANDLE_NOT_SET);
        assert_eq!(slot::<InPointer>(c, 13)(c, handle as *const c_void), S_OK);
        assert_eq!(slot::<ByIid>(c, 14)(c, &guid(IID_IAUDIOCAPTURECLIENT), &mut out), AUDCLNT_E_WRONG_ENDPOINT_TYPE);
        assert_eq!(slot::<ByIid>(c, 14)(c, &guid(IID_ISIMPLEAUDIOVOLUME), &mut out), E_NOINTERFACE);
        assert!(out.is_null());
    }
    let mut render = null_mut();
    let mut clock = null_mut();
    let mut padding = 0;
    // SAFETY: as above, then the render client's methods.
    unsafe {
        assert_eq!(slot::<ByIid>(c, 14)(c, &guid(IID_IAUDIORENDERCLIENT), &mut render), S_OK);
        assert_eq!(slot::<ByIid>(c, 14)(c, &guid(IID_IAUDIOCLOCK), &mut clock), S_OK);
        let (mut data, mut refused) = (null_mut(), std::ptr::dangling_mut());
        assert_eq!(slot::<GetBuffer>(render, 3)(render, frames + 1, &mut refused), AUDCLNT_E_BUFFER_TOO_LARGE);
        assert!(refused.is_null());
        assert_eq!(slot::<GetBuffer>(render, 3)(render, frames, &mut data), S_OK);
        assert_eq!(data as usize % 16, 0, "sample-aligned");
        assert_eq!(slot::<GetBuffer>(render, 3)(render, 1, &mut refused), AUDCLNT_E_OUT_OF_ORDER);
        assert_eq!(slot::<GetBuffer>(render, 3)(render, 0, &mut refused), AUDCLNT_E_OUT_OF_ORDER);
        std::slice::from_raw_parts_mut(data.cast::<f32>(), frames as usize * 2).fill(0.125);
        assert_eq!(slot::<ReleaseBuffer>(render, 4)(render, frames + 1, 0), AUDCLNT_E_INVALID_SIZE);
        assert_eq!(slot::<ReleaseBuffer>(render, 4)(render, frames, 0), S_OK);
        assert_eq!(slot::<ReleaseBuffer>(render, 4)(render, 1, 0), AUDCLNT_E_OUT_OF_ORDER);
        assert_eq!(slot::<OutU32>(c, 6)(c, &mut padding), S_OK);
        assert_eq!(padding, frames, "pre-filled");

        assert_eq!(slot::<Call>(c, 10)(c), S_OK);
        assert_eq!(slot::<Call>(c, 10)(c), AUDCLNT_E_NOT_STOPPED);
        assert_eq!(slot::<Call>(c, 12)(c), AUDCLNT_E_NOT_STOPPED, "Reset while running");
    }
    let started = Instant::now();
    for _ in 0..10 {
        assert!(event.wait(Duration::from_millis(500)));
        // SAFETY: the client's loop: padding, then fill the rest with silence.
        unsafe {
            assert_eq!(slot::<OutU32>(c, 6)(c, &mut padding), S_OK);
            let mut data = null_mut();
            let room = frames - padding;
            assert_eq!(slot::<GetBuffer>(render, 3)(render, room, &mut data), S_OK);
            assert_eq!(slot::<ReleaseBuffer>(render, 4)(render, room, 0x2), S_OK);
        }
    }
    let elapsed = started.elapsed();
    let times = event.times();
    let interval = median_interval(&times[1..]);
    eprintln!("plain stream: {} events, median period {interval:?}", times.len());
    assert!((Duration::from_millis(7)..=Duration::from_millis(14)).contains(&interval), "a period of {interval:?}");
    let (mut position, mut counter, mut frequency) = (0, 0, 0);
    // SAFETY: the clock's methods, then Stop and Reset.
    unsafe {
        assert_eq!(slot::<Frequency>(clock, 3)(clock, &mut frequency), S_OK);
        assert_eq!(frequency, 48_000 * 8);
        assert_eq!(slot::<Position>(clock, 4)(clock, &mut position, &mut counter), S_OK);
        assert!(counter > 0);
        let played = position / 8;
        assert_eq!(position % 8, 0);
        eprintln!("plain stream: {played} frames played in {elapsed:?} of events");
        // Ten events: eight periods or more taken, at real time's pace.
        assert!(played >= 8 * 480, "{played} frames played");
        assert!(played <= (elapsed.as_secs_f64() * 48_000.0) as u64 + 2 * 480, "{played} frames in {elapsed:?}");

        assert_eq!(slot::<Call>(c, 11)(c), S_OK);
        assert_eq!(slot::<Call>(c, 11)(c), S_FALSE, "already stopped");
        let set = event.times().len();
        assert_eq!(slot::<Call>(c, 12)(c), S_OK);
        assert_eq!(slot::<OutU32>(c, 6)(c, &mut padding), S_OK);
        assert_eq!(padding, 0);
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(event.times().len(), set, "no event once stopped");
    }
    assert_eq!((release(render), release(clock), release(c)), (0, 0, 0));
    assert_eq!((release(device), release(e)), (0, 0));
}

/// IUnknown's rules on every object, and the interfaces not served.
#[test]
fn objects_answer_their_interfaces_and_count_references() {
    let e = enumerator();
    let (hr, same) = query(e, IID_IUNKNOWN);
    assert_eq!((hr, same), (S_OK, e));
    let (hr, same) = query(e, IID_IMMDEVICEENUMERATOR);
    assert_eq!((hr, same), (S_OK, e));
    assert_eq!(release(e), 2);
    assert_eq!(release(e), 1);
    let (hr, none) = query(e, IID_IMMDEVICE);
    assert_eq!((hr, none), (E_NOINTERFACE, null_mut()));
    // SAFETY: QueryInterface with no out pointer.
    assert_eq!(unsafe { slot::<Query>(e, 0)(e, &guid(IID_IUNKNOWN), null_mut()) }, E_POINTER);
    // SAFETY: AddRef.
    assert_eq!(unsafe { slot::<Count>(e, 1)(e) }, 2);
    assert_eq!(release(e), 1);

    let device = default_device(e);
    assert_eq!(query(device, IID_IMMENDPOINT), (E_NOINTERFACE, null_mut()));
    let (_, client) = activate(device, IID_IAUDIOCLIENT);
    for iid in [IID_IAUDIOCLIENT2, IID_IAUDIOCLIENT3] {
        assert_eq!(query(client, iid), (E_NOINTERFACE, null_mut()));
    }
    let (_, spatial) = activate(device, IID_ISPATIALAUDIOCLIENT);
    assert_eq!(query(spatial, IID_ISPATIALAUDIOCLIENT2), (E_NOINTERFACE, null_mut()));
    let (hr, same) = query(spatial, IID_ISPATIALAUDIOCLIENT);
    assert_eq!((hr, same), (S_OK, spatial));
    assert_eq!(release(spatial), 1);
    let params = Params { format: (&raw const OBJECT_FORMAT).cast(), mask: 0x6, min: 0, max: 0, category: 6, event: 0, notify: 0 };
    let (hr, stream) = activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAMBASE);
    assert_eq!(hr, S_OK);
    assert_eq!(query(stream, IID_ISPATIALAUDIOOBJECTRENDERSTREAM), (S_OK, stream));
    assert_eq!(release(stream), 1);
    for object in [stream, spatial, client, device, e] {
        assert_eq!(release(object), 0);
    }
}

static OBJECT_FORMAT: WaveFormat = Format::OBJECT.wave_format();

/// One render endpoint; capture has none, as on a PC without a microphone.
#[test]
fn the_endpoint_is_render_only() {
    let e = enumerator();
    let mut out = std::ptr::dangling_mut();
    let mut count = u32::MAX;
    let id: Vec<u16> = endpoint::DEVICE_ID.to_uppercase().encode_utf16().chain([0]).collect();
    let other: Vec<u16> = "{0.0.1.00000000}.{x}\0".encode_utf16().collect();
    // SAFETY: the enumerator's methods with local pointers.
    unsafe {
        let default = slot::<DefaultEndpoint>(e, 4);
        assert_eq!(default(e, 1, 0, &mut out), E_NOTFOUND);
        assert!(out.is_null());
        assert_eq!(default(e, 2, 0, &mut out), E_INVALIDARG);
        assert_eq!(default(e, 0, 3, &mut out), E_INVALIDARG);
        assert_eq!(default(e, 0, 2, &mut out), S_OK, "the communications role too");
        assert_eq!(release(out), 0);
        let flow = slot::<Flow>(e, 3);
        for (data_flow, mask, expected) in [(1, 1, 0), (0, 2, 0), (2, 0xF, 1)] {
            assert_eq!(flow(e, data_flow, mask, &mut out), S_OK);
            assert_eq!(slot::<OutU32>(out, 3)(out, &mut count), S_OK);
            assert_eq!(count, expected, "flow {data_flow} mask {mask}");
            let mut device = std::ptr::dangling_mut();
            assert_eq!(slot::<Item>(out, 4)(out, count, &mut device), E_INVALIDARG);
            assert!(device.is_null());
            assert_eq!(release(out), 0);
        }
        assert_eq!(flow(e, 0, 0, &mut out), E_INVALIDARG);
        assert_eq!(flow(e, 3, 1, &mut out), E_INVALIDARG);
        assert_eq!(slot::<ById>(e, 5)(e, id.as_ptr(), &mut out), S_OK, "ids compare without case");
        let device = out;
        assert_eq!(slot::<ById>(e, 5)(e, other.as_ptr(), &mut out), E_NOTFOUND);
        assert_eq!(slot::<OutU32>(device, 6)(device, &mut count), S_OK);
        assert_eq!(count, 1, "DEVICE_STATE_ACTIVE");
        assert_eq!(activate(device, IID_IAUDIOENDPOINTVOLUME), (E_NOINTERFACE, null_mut()));
        assert_eq!(release(device), 0);
    }
    assert_eq!(release(e), 0);
}

fn key(fmtid: u128, pid: u32) -> [u8; 20] {
    let mut k = [0u8; 20];
    let g = guid(fmtid);
    k[..4].copy_from_slice(&g.data1.to_le_bytes());
    k[4..6].copy_from_slice(&g.data2.to_le_bytes());
    k[6..8].copy_from_slice(&g.data3.to_le_bytes());
    k[8..16].copy_from_slice(&g.data4);
    k[16..].copy_from_slice(&pid.to_le_bytes());
    k
}

/// The read-only property store: Bink's friendly-name lookup gets a string,
/// unknown keys read as empty, writes are refused.
#[test]
fn the_property_store_names_the_output() {
    let e = enumerator();
    let device = default_device(e);
    let mut store = null_mut();
    let mut count = 0;
    // SAFETY: the device's and the store's methods with local pointers;
    // values are cleared with PropVariantClear as Bink clears them.
    unsafe {
        assert_eq!(slot::<OpenStore>(device, 4)(device, 1, &mut store), E_ACCESSDENIED);
        assert!(store.is_null());
        assert_eq!(slot::<OpenStore>(device, 4)(device, 0, &mut store), S_OK);
        assert_eq!(slot::<OutU32>(store, 3)(store, &mut count), S_OK);
        assert_eq!(count, 7);
        let get = slot::<GetValue>(store, 5);
        let mut value = [u64::MAX; 3];
        assert_eq!(get(store, &key(0xA45C254E_DF1C_4EFD_8020_67D146A850E0, 14), &mut value), S_OK);
        assert_eq!(value[0] & 0xFFFF, 31, "VT_LPWSTR");
        assert_eq!(crate::wide_string(value[1] as *const u16).unwrap(), "Speakers (Sunset Linux silent output)");
        assert_eq!(crate::com::PropVariantClear(value.as_mut_ptr().cast()), S_OK);
        assert_eq!(get(store, &key(0x1DA5D803_D492_4EDD_8C23_E0C0FFEE7F0E, 0), &mut value), S_OK);
        assert_eq!((value[0] & 0xFFFF, value[1] as u32), (19, 1), "VT_UI4 Speakers");
        assert_eq!(get(store, &key(0xF19F064D_082C_4E27_BC73_6882A1BB8E4C, 0), &mut value), S_OK);
        assert_eq!((value[0] & 0xFFFF, value[1] as u32), (65, 40), "VT_BLOB");
        assert_eq!(read_format(value[2] as *const c_void), Format::MIX);
        assert_eq!(crate::com::PropVariantClear(value.as_mut_ptr().cast()), S_OK);
        value = [u64::MAX; 3];
        assert_eq!(get(store, &key(0x1234, 9), &mut value), S_OK);
        assert_eq!(value, [0, 0, 0], "VT_EMPTY");
        assert_eq!(slot::<GetValue>(store, 6)(store, &key(0x1234, 9), &mut value), STG_E_ACCESSDENIED);
    }
    assert_eq!((release(store), release(device), release(e)), (0, 0, 0));
}

/// Windows' order of a pass and its rules on objects, and the stream
/// activations it refuses.
#[test]
fn spatial_passes_keep_windows_order_and_object_rules() {
    let e = enumerator();
    let device = default_device(e);
    let (_, spatial) = activate(device, IID_ISPATIALAUDIOCLIENT);
    let format: *const c_void = (&raw const OBJECT_FORMAT).cast();
    let stereo = Format::MIX.in_task_memory();
    let mut params = Params { format: stereo, mask: 0x6, min: 0, max: 0, category: 6, event: 0, notify: 0 };
    assert_eq!(activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAM), (AUDCLNT_E_UNSUPPORTED_FORMAT, null_mut()));
    // SAFETY: a format of ours, in task memory.
    unsafe { crate::com::CoTaskMemFree(stereo) };
    params.format = format;
    assert_eq!(activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORHRTF), (SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE, null_mut()));
    params.mask = 0x7;
    assert_eq!(activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAM), (E_INVALIDARG, null_mut()), "Dynamic in the static mask");
    params.mask = 0x6;
    let variant: [u64; 3] = [8, 40, (&raw const params) as u64];
    let mut out = std::ptr::dangling_mut();
    let (mut x, mut y, mut z) = (0.0, 0.0, 0.0);
    let mut value = u32::MAX;
    // SAFETY: the spatial client's methods with local pointers.
    unsafe {
        let activate = slot::<StreamActivate>(spatial, 10);
        assert_eq!(activate(spatial, variant.as_ptr().cast(), &guid(IID_ISPATIALAUDIOOBJECTRENDERSTREAM), &mut out), E_INVALIDARG, "not a VT_BLOB");
        assert_eq!(slot::<OutU32>(spatial, 5)(spatial, &mut value), S_OK);
        assert_eq!(value, 0, "no dynamic objects");
        assert_eq!(slot::<OutU32>(spatial, 4)(spatial, &mut value), S_OK);
        assert_eq!(value, 0x6, "a stereo bed");
        assert_eq!(slot::<StaticPosition>(spatial, 3)(spatial, 0x2, &mut x, &mut y, &mut z), S_OK);
        assert!(x < 0.0 && y == 0.0 && z < 0.0, "front left: left and ahead ({x}, {y}, {z})");
        assert_eq!(slot::<StaticPosition>(spatial, 3)(spatial, 0x1, &mut x, &mut y, &mut z), E_INVALIDARG);
        let available = slot::<Query>(spatial, 9);
        assert_eq!(available(spatial, &guid(IID_ISPATIALAUDIOOBJECTRENDERSTREAM), null_mut()), S_OK);
        assert_eq!(available(spatial, &guid(IID_ISPATIALAUDIOOBJECTRENDERSTREAMFORMETADATA), null_mut()), SPTLAUDCLNT_E_STREAM_NOT_AVAILABLE);
    }
    let (hr, stream) = activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAM);
    assert_eq!(hr, S_OK);
    let begin = slot::<TwoU32>(stream, 8);
    let end = slot::<Call>(stream, 9);
    let activate_object = slot::<ObjectActivate>(stream, 10);
    let (mut available, mut frames) = (0, 0);
    let mut object = null_mut();
    // SAFETY: the stream's and its objects' methods with local pointers.
    unsafe {
        assert_eq!(slot::<OutU32>(stream, 3)(stream, &mut value), S_OK);
        assert_eq!(value, 0);
        assert_eq!(slot::<ByIid>(stream, 4)(stream, &guid(IID_IAUDIOCLOCK), &mut out), E_NOINTERFACE);
        assert_eq!(activate_object(stream, 0x8, &mut out), SPTLAUDCLNT_E_STATIC_OBJECT_NOT_AVAILABLE, "front centre is not in the mask");
        assert_eq!(activate_object(stream, 0x1, &mut out), SPTLAUDCLNT_E_NO_MORE_OBJECTS, "no dynamic objects asked");
        assert_eq!(activate_object(stream, 0x6, &mut out), E_INVALIDARG, "two types");
        assert_eq!(activate_object(stream, 0, &mut out), E_INVALIDARG);
        assert!(out.is_null());
        assert_eq!(activate_object(stream, 0x2, &mut object), S_OK);
        assert_eq!(activate_object(stream, 0x2, &mut out), SPTLAUDCLNT_E_OBJECT_ALREADY_ACTIVE);
        let (mut buffer, mut bytes) = (null_mut(), 0);
        let get_buffer = slot::<ObjectBuffer>(object, 3);
        assert_eq!(get_buffer(object, &mut buffer, &mut bytes), SPTLAUDCLNT_E_OUT_OF_ORDER, "outside a pass");
        assert_eq!(end(stream), SPTLAUDCLNT_E_OUT_OF_ORDER);
        assert_eq!(begin(stream, &mut available, &mut frames), S_OK);
        assert_eq!(begin(stream, &mut available, &mut frames), SPTLAUDCLNT_E_OUT_OF_ORDER);
        assert_eq!(get_buffer(object, &mut buffer, &mut bytes), S_OK);
        assert_eq!(slot::<EndOfStream>(object, 4)(object, 100), S_OK);
        let mut active = 0;
        assert_eq!(slot::<IsActive>(object, 5)(object, &mut active), S_OK);
        assert_eq!(active, 1, "active until the pass ends");
        assert_eq!(end(stream), S_OK);
        assert_eq!(slot::<IsActive>(object, 5)(object, &mut active), S_OK);
        assert_eq!(active, 0);
        assert_eq!(slot::<OutU32>(object, 6)(object, &mut value), S_OK);
        assert_eq!(value, 0x2);
        assert_eq!(begin(stream, &mut available, &mut frames), S_OK);
        assert_eq!(get_buffer(object, &mut buffer, &mut bytes), SPTLAUDCLNT_E_RESOURCES_INVALIDATED);
        assert_eq!(activate_object(stream, 0x2, &mut out), S_OK, "an ended type may be had again");
        assert_eq!(end(stream), S_OK);
        assert_eq!(slot::<Call>(stream, 7)(stream), S_OK, "Reset");
        assert_eq!(slot::<Call>(stream, 6)(stream), S_OK, "Stop when stopped");
    }
    for o in [out, object, stream, spatial, device, e] {
        assert_eq!(release(o), 0);
    }
}

type SetPosition = unsafe extern "win64" fn(*mut c_void, f32, f32, f32) -> i32;
type SetVolume = unsafe extern "win64" fn(*mut c_void, f32) -> i32;

/// Dynamic objects up to the stream's maximum, and the float arguments of
/// `SetPosition` and `SetVolume` arriving through win64 calls.
#[test]
fn dynamic_objects_count_against_the_stream_s_maximum() {
    let e = enumerator();
    let device = default_device(e);
    let (_, spatial) = activate(device, IID_ISPATIALAUDIOCLIENT);
    let params = Params { format: (&raw const OBJECT_FORMAT).cast(), mask: 0x2, min: 0, max: 2, category: 6, event: 0, notify: 0 };
    let (hr, stream) = activate_stream(spatial, &params, IID_ISPATIALAUDIOOBJECTRENDERSTREAM);
    assert_eq!(hr, S_OK);
    let activate_object = slot::<ObjectActivate>(stream, 10);
    let available = slot::<OutU32>(stream, 3);
    let (mut a, mut b, mut c, mut front) = (null_mut(), null_mut(), std::ptr::dangling_mut(), null_mut());
    let mut count = u32::MAX;
    // SAFETY: the stream's and its objects' methods with local pointers.
    unsafe {
        assert_eq!(available(stream, &mut count), S_OK);
        assert_eq!(count, 2);
        assert_eq!(activate_object(stream, 0x1, &mut a), S_OK);
        assert_eq!(activate_object(stream, 0x1, &mut b), S_OK);
        assert_eq!(activate_object(stream, 0x1, &mut c), SPTLAUDCLNT_E_NO_MORE_OBJECTS);
        assert!(c.is_null());
        assert_eq!(available(stream, &mut count), S_OK);
        assert_eq!(count, 0);
        assert_eq!(activate_object(stream, 0x2, &mut front), S_OK, "static objects do not count");

        assert_eq!(slot::<SetVolume>(a, 8)(a, 0.5), S_OK);
        assert_eq!(slot::<SetVolume>(a, 8)(a, 2.0), E_INVALIDARG, "volumes go from 0 to 1");
        assert_eq!(slot::<SetVolume>(a, 8)(a, -0.25), E_INVALIDARG);
        assert_eq!(slot::<SetPosition>(a, 7)(a, 1.0, 0.0, 0.0), S_OK);
        assert_eq!(slot::<SetPosition>(front, 7)(front, 1.0, 2.0, 3.0), S_OK);
        let (mut frames, mut buffer, mut bytes) = (0, null_mut(), 0);
        assert_eq!(slot::<TwoU32>(stream, 8)(stream, &mut count, &mut frames), S_OK);
        assert_eq!(count, 0, "no dynamic object left to activate");
        assert_eq!(slot::<ObjectBuffer>(a, 3)(a, &mut buffer, &mut bytes), S_OK);
        assert_eq!(slot::<Call>(stream, 9)(stream), S_OK);
    }
    assert_eq!(release(b), 0);
    // SAFETY: as above.
    unsafe {
        assert_eq!(available(stream, &mut count), S_OK);
        assert_eq!(count, 1, "a released dynamic object frees its place");
    }
    for o in [a, front, stream, spatial, device, e] {
        assert_eq!(release(o), 0);
    }
}

/// What the output gets: objects folded to stereo, clients' samples
/// converted.
#[test]
fn objects_and_client_frames_fold_to_stereo() {
    let half = std::f32::consts::FRAC_1_SQRT_2;
    assert_eq!(output::gains(0x2, [0.0; 3]), (1.0, 0.0));
    assert_eq!(output::gains(0x4, [0.0; 3]), (0.0, 1.0));
    assert_eq!(output::gains(0x8, [0.0; 3]), (half, half));
    assert_eq!(output::gains(0x10, [0.0; 3]), (0.0, 0.0));
    assert_eq!(output::gains(0x20, [0.0; 3]), (half, 0.0));
    let (left, right) = output::gains(0x1, [1.0, 0.0, 0.0]);
    assert!(left.abs() < 1e-6 && (right - 1.0).abs() < 1e-6, "a dynamic object on the right ({left}, {right})");
    let (left, right) = output::gains(0x1, [0.0, 0.0, -1.0]);
    assert!((left - right).abs() < 1e-6, "one ahead is centred");

    let mut mix = [0.0f32; 4];
    let pcm16 = Format { rate: 48_000, channels: 2, bits: 16, float: false, mask: 0x3 };
    let bytes: Vec<u8> = [16_384i16, -32_768, 0, 32_767].iter().flat_map(|s| s.to_le_bytes()).collect();
    output::add_frames(&pcm16, &bytes, &mut mix);
    assert_eq!(mix, [0.5, -1.0, 0.0, 32_767.0 / 32_768.0]);
    let mut mix = [0.0f32; 4];
    let mono24 = Format { rate: 48_000, channels: 1, bits: 24, float: false, mask: 0 };
    output::add_frames(&mono24, &[0x00, 0x00, 0xC0, 0x00, 0x00, 0x40], &mut mix);
    assert_eq!(mix, [-0.5, -0.5, 0.5, 0.5]);
}

/// Formats read back as written, and malformed ones are refused.
#[test]
fn formats_read_as_windows_writes_them() {
    for f in [Format::MIX, Format::OBJECT] {
        let w = f.wave_format();
        assert_eq!(read_format((&raw const w).cast()), f);
    }
    // A plain WAVEFORMATEX: PCM, 16-bit stereo.
    let plain: [u16; 9] = [1, 2, 0xBB80, 0, 0xEE00, 2, 4, 16, 0];
    assert_eq!(read_format(plain.as_ptr().cast()), Format { rate: 48_000, channels: 2, bits: 16, float: false, mask: 0 });
    let mut wrong_block = plain;
    wrong_block[6] = 3;
    // SAFETY: local formats.
    unsafe {
        assert_eq!(Format::read(wrong_block.as_ptr().cast()), None);
        let mut other = Format::MIX.wave_format();
        other.subtype = guid(0x12345678_0000_0010_8000_00AA00389B71);
        assert_eq!(Format::read((&raw const other).cast()), None);
        assert_eq!(Format::read(null()), None);
    }
}
