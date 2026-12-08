//! The endpoint side: the device enumerator, its collections, the one render
//! device and its property store.
//!
//! One active render endpoint, the default for every role, listed in the
//! render collections as Windows lists an active device. Registering an
//! endpoint notification client is accepted (nothing is ever sent: the
//! device never changes). Ids and property values are task memory, which
//! callers free with `CoTaskMemFree` and `PropVariantClear` as they free
//! Windows'. `PKEY_Device_FriendlyName` is a string (`VT_LPWSTR`), as on every
//! Windows endpoint: callers look endpoints up by that name.

use std::ffi::c_void;

use windows_sys::core::GUID;

use super::{
    Class, E_ACCESSDENIED, E_INVALIDARG, E_NOINTERFACE, E_NOTFOUND, E_POINTER, Format, IID_IAUDIOCLIENT,
    IID_IMMDEVICE, IID_IMMDEVICECOLLECTION, IID_IMMDEVICEENUMERATOR, IID_IPROPERTYSTORE, IID_ISPATIALAUDIOCLIENT, Object,
    S_OK, STG_E_ACCESSDENIED, Unknown, WaveFormat, first_time, guid_at, guid_text, hand_out, refused, task_string,
};

/// The device's id, shaped as Windows shapes an endpoint's.
pub(super) const DEVICE_ID: &str = "{0.0.0.00000000}.{6d4c7a52-0b9e-4f1d-a8c3-44524e555800}";
const FRIENDLY_NAME: &str = "Speakers (Sunset Linux silent output)";
const DESCRIPTION: &str = "Speakers";
const INTERFACE_NAME: &str = "Sunset Linux silent output";

// `EDataFlow`, `ERole`, `DEVICE_STATE_*`.
const E_RENDER: i32 = 0;
const E_CAPTURE: i32 = 1;
const E_ALL: i32 = 2;
const ROLES: std::ops::RangeInclusive<i32> = 0..=2;
const DEVICE_STATE_ACTIVE: u32 = 1;
const DEVICE_STATEMASK_ALL: u32 = 0xF;
/// `STGM_READ`; `STGM_WRITE` and `STGM_READWRITE` are 1 and 2.
const STGM_READ: u32 = 0;

/// A new enumerator, as `CoCreateInstance` hands it out.
pub(super) fn enumerator() -> *mut c_void {
    hand_out(&ENUMERATOR, Enumerator)
}

fn device() -> *mut c_void {
    hand_out(&DEVICE, Device)
}

// IMMDeviceEnumerator.

struct Enumerator;

impl Class for Enumerator {
    const NAME: &'static str = "IMMDeviceEnumerator";
    const IIDS: &'static [u128] = &[IID_IMMDEVICEENUMERATOR];
}

#[repr(C)]
struct EnumeratorMethods {
    unknown: Unknown<Enumerator>,
    enum_audio_endpoints: unsafe extern "win64" fn(*mut Object<Enumerator>, i32, u32, *mut *mut c_void) -> i32,
    get_default_audio_endpoint: unsafe extern "win64" fn(*mut Object<Enumerator>, i32, i32, *mut *mut c_void) -> i32,
    get_device: unsafe extern "win64" fn(*mut Object<Enumerator>, *const u16, *mut *mut c_void) -> i32,
    register_endpoint_notification_callback: unsafe extern "win64" fn(*mut Object<Enumerator>, *mut c_void) -> i32,
    unregister_endpoint_notification_callback: unsafe extern "win64" fn(*mut Object<Enumerator>, *mut c_void) -> i32,
}

static ENUMERATOR: EnumeratorMethods = EnumeratorMethods {
    unknown: Unknown::METHODS,
    enum_audio_endpoints,
    get_default_audio_endpoint,
    get_device,
    register_endpoint_notification_callback,
    unregister_endpoint_notification_callback,
};

unsafe extern "win64" fn enum_audio_endpoints(_this: *mut Object<Enumerator>, flow: i32, mask: u32, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    if !(E_RENDER..=E_ALL).contains(&flow) || mask == 0 || mask & !DEVICE_STATEMASK_ALL != 0 {
        return E_INVALIDARG;
    }
    let count = u32::from(flow != E_CAPTURE && mask & DEVICE_STATE_ACTIVE != 0);
    // SAFETY: as above.
    unsafe { out.write(hand_out(&COLLECTION, Collection { count })) };
    S_OK
}

unsafe extern "win64" fn get_default_audio_endpoint(_this: *mut Object<Enumerator>, flow: i32, role: i32, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    if !ROLES.contains(&role) {
        return E_INVALIDARG;
    }
    match flow {
        E_RENDER => {
            if first_time("default endpoint".into()) {
                tracing::info!(role, "WASAPI: the default render endpoint (48 kHz stereo output)");
            }
            // SAFETY: as above.
            unsafe { out.write(device()) };
            S_OK
        }
        E_CAPTURE => E_NOTFOUND,
        _ => E_INVALIDARG,
    }
}

unsafe extern "win64" fn get_device(_this: *mut Object<Enumerator>, id: *const u16, out: *mut *mut c_void) -> i32 {
    if out.is_null() || id.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer and NUL-terminated id.
    unsafe {
        out.write(std::ptr::null_mut());
        if !crate::wide_string(id).is_some_and(|id| id.eq_ignore_ascii_case(DEVICE_ID)) {
            return E_NOTFOUND;
        }
        out.write(device());
    }
    S_OK
}

unsafe extern "win64" fn register_endpoint_notification_callback(_this: *mut Object<Enumerator>, client: *mut c_void) -> i32 {
    if client.is_null() { E_POINTER } else { S_OK }
}

unsafe extern "win64" fn unregister_endpoint_notification_callback(_this: *mut Object<Enumerator>, client: *mut c_void) -> i32 {
    if client.is_null() { E_POINTER } else { S_OK }
}

// IMMDeviceCollection.

struct Collection {
    count: u32,
}

impl Class for Collection {
    const NAME: &'static str = "IMMDeviceCollection";
    const IIDS: &'static [u128] = &[IID_IMMDEVICECOLLECTION];
}

#[repr(C)]
struct CollectionMethods {
    unknown: Unknown<Collection>,
    get_count: unsafe extern "win64" fn(*mut Object<Collection>, *mut u32) -> i32,
    item: unsafe extern "win64" fn(*mut Object<Collection>, u32, *mut *mut c_void) -> i32,
}

static COLLECTION: CollectionMethods = CollectionMethods { unknown: Unknown::METHODS, get_count, item };

unsafe extern "win64" fn get_count(this: *mut Object<Collection>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our collections; the caller's out pointer.
    unsafe { out.write(super::data(this).count) };
    S_OK
}

unsafe extern "win64" fn item(this: *mut Object<Collection>, index: u32, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our collections; the caller's out pointer.
    unsafe {
        out.write(std::ptr::null_mut());
        if index >= super::data(this).count {
            return E_INVALIDARG;
        }
        out.write(device());
    }
    S_OK
}

// IMMDevice.

struct Device;

impl Class for Device {
    const NAME: &'static str = "IMMDevice";
    const IIDS: &'static [u128] = &[IID_IMMDEVICE];
}

#[repr(C)]
struct DeviceMethods {
    unknown: Unknown<Device>,
    activate: unsafe extern "win64" fn(*mut Object<Device>, *const GUID, u32, *const c_void, *mut *mut c_void) -> i32,
    open_property_store: unsafe extern "win64" fn(*mut Object<Device>, u32, *mut *mut c_void) -> i32,
    get_id: unsafe extern "win64" fn(*mut Object<Device>, *mut *mut u16) -> i32,
    get_state: unsafe extern "win64" fn(*mut Object<Device>, *mut u32) -> i32,
}

static DEVICE: DeviceMethods = DeviceMethods { unknown: Unknown::METHODS, activate, open_property_store, get_id, get_state };

/// `Activate(iid, context, params, out)`: the clients the title uses; the
/// activation parameters (a loopback request, a spatial client's options)
/// are not read.
unsafe extern "win64" fn activate(_this: *mut Object<Device>, iid: *const GUID, _context: u32, _params: *const c_void, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer and interface id.
    let asked = unsafe {
        out.write(std::ptr::null_mut());
        guid_at(iid.cast())
    };
    let object = match asked {
        Some(IID_IAUDIOCLIENT) => super::client::new(),
        Some(IID_ISPATIALAUDIOCLIENT) => super::spatial::client(),
        None => return E_POINTER,
        Some(_) => {
            refused(Device::NAME, "Activate", asked);
            return E_NOINTERFACE;
        }
    };
    // SAFETY: as above.
    unsafe { out.write(object) };
    S_OK
}

unsafe extern "win64" fn open_property_store(_this: *mut Object<Device>, access: u32, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    if access & 3 != STGM_READ {
        return E_ACCESSDENIED;
    }
    // SAFETY: as above.
    unsafe { out.write(hand_out(&STORE, Store)) };
    S_OK
}

unsafe extern "win64" fn get_id(_this: *mut Object<Device>, out: *mut *mut u16) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer; the string is the caller's to free.
    unsafe { out.write(task_string(DEVICE_ID)) };
    S_OK
}

unsafe extern "win64" fn get_state(_this: *mut Object<Device>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(DEVICE_STATE_ACTIVE) };
    S_OK
}

// IPropertyStore, read only.

struct Store;

impl Class for Store {
    const NAME: &'static str = "IPropertyStore";
    const IIDS: &'static [u128] = &[IID_IPROPERTYSTORE];
}

#[repr(C)]
struct StoreMethods {
    unknown: Unknown<Store>,
    get_count: unsafe extern "win64" fn(*mut Object<Store>, *mut u32) -> i32,
    get_at: unsafe extern "win64" fn(*mut Object<Store>, u32, *mut Key) -> i32,
    get_value: unsafe extern "win64" fn(*mut Object<Store>, *const Key, *mut Variant) -> i32,
    set_value: unsafe extern "win64" fn(*mut Object<Store>, *const Key, *const Variant) -> i32,
    commit: unsafe extern "win64" fn(*mut Object<Store>) -> i32,
}

static STORE: StoreMethods = StoreMethods { unknown: Unknown::METHODS, get_count: store_count, get_at, get_value, set_value, commit };

/// `PROPERTYKEY`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Key {
    fmtid: GUID,
    pid: u32,
}

/// `PROPVARIANT`: the type, three reserved words, then the value (16 bytes).
#[repr(C)]
struct Variant {
    kind: u16,
    reserved: [u16; 3],
    value: [u64; 2],
}

const _: () = assert!(size_of::<Key>() == 20 && size_of::<Variant>() == 24);

const VT_EMPTY: u16 = 0;
const VT_UI4: u16 = 19;
const VT_LPWSTR: u16 = 31;
const VT_BLOB: u16 = 65;

enum Value {
    Text(&'static str),
    Number(u32),
    /// The mix format, a `WAVEFORMATEXTENSIBLE` blob.
    MixFormat,
}

const DEVICE_PROPERTIES: u128 = 0xA45C254E_DF1C_4EFD_8020_67D146A850E0;
const ENDPOINT_PROPERTIES: u128 = 0x1DA5D803_D492_4EDD_8C23_E0C0FFEE7F0E;

/// What the store holds, by key.
static PROPERTIES: [((u128, u32), Value); 7] = [
    // PKEY_Device_FriendlyName
    ((DEVICE_PROPERTIES, 14), Value::Text(FRIENDLY_NAME)),
    // PKEY_Device_DeviceDesc
    ((DEVICE_PROPERTIES, 2), Value::Text(DESCRIPTION)),
    // PKEY_DeviceInterface_FriendlyName
    ((0x026E516E_B814_414B_83CD_856D6FEF4822, 2), Value::Text(INTERFACE_NAME)),
    // PKEY_AudioEndpoint_FormFactor: Speakers.
    ((ENDPOINT_PROPERTIES, 0), Value::Number(1)),
    // PKEY_AudioEndpoint_PhysicalSpeakers: KSAUDIO_SPEAKER_STEREO.
    ((ENDPOINT_PROPERTIES, 3), Value::Number(super::STEREO_MASK)),
    // PKEY_AudioEndpoint_GUID: the id's second half.
    ((ENDPOINT_PROPERTIES, 4), Value::Text(DEVICE_ID.split_at(17).1)),
    // PKEY_AudioEngine_DeviceFormat
    ((0xF19F064D_082C_4E27_BC73_6882A1BB8E4C, 0), Value::MixFormat),
];

unsafe extern "win64" fn store_count(_this: *mut Object<Store>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(PROPERTIES.len() as u32) };
    S_OK
}

unsafe extern "win64" fn get_at(_this: *mut Object<Store>, index: u32, out: *mut Key) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    let Some(&((fmtid, pid), _)) = PROPERTIES.get(index as usize) else { return E_INVALIDARG };
    // SAFETY: the caller's out pointer.
    unsafe { out.write_unaligned(Key { fmtid: GUID::from_u128(fmtid), pid }) };
    S_OK
}

/// `GetValue(key, out)`: a key the store does not hold reads as `VT_EMPTY`
/// with `S_OK`, as Windows answers it. Every key asked is logged once.
unsafe extern "win64" fn get_value(_this: *mut Object<Store>, key: *const Key, out: *mut Variant) -> i32 {
    if key.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's key and PROPVARIANT, possibly unaligned.
    let (fmtid, pid) = unsafe { (guid_at(key.cast()), key.read_unaligned().pid) };
    let value = PROPERTIES.iter().find(|((f, p), _)| Some(*f) == fmtid && *p == pid).map(|(_, v)| v);
    let fmtid = guid_text(fmtid);
    if first_time(format!("property {fmtid} {pid}")) {
        tracing::info!(%fmtid, pid, served = value.is_some(), "WASAPI: endpoint property asked");
    }
    let (kind, value) = match value {
        None => (VT_EMPTY, [0, 0]),
        Some(Value::Number(n)) => (VT_UI4, [u64::from(*n), 0]),
        Some(Value::Text(text)) => (VT_LPWSTR, [task_string(text) as u64, 0]),
        Some(Value::MixFormat) => (VT_BLOB, [size_of::<WaveFormat>() as u64, Format::MIX.in_task_memory() as u64]),
    };
    // SAFETY: as above; what it points to is the caller's to clear.
    unsafe { out.write_unaligned(Variant { kind, reserved: [0; 3], value }) };
    S_OK
}

/// The store is opened for reading (`STGM_READ`).
unsafe extern "win64" fn set_value(_this: *mut Object<Store>, _key: *const Key, _value: *const Variant) -> i32 {
    STG_E_ACCESSDENIED
}

unsafe extern "win64" fn commit(_this: *mut Object<Store>) -> i32 {
    STG_E_ACCESSDENIED
}
