//! COM objects for the title: their methods take the Windows x64 convention
//! (`win64`), where the host's here take System V (vkd3d-proton's, and this
//! crate's own `windows`-implemented ones).
//!
//! On Windows `sunset_gpu::root` hands the host's root signature blobs and
//! deserializers straight to the title (`d3d12_xs!D3D12SerializeRootSignature`
//! and its versioned form, `D3D10CreateBlob`,
//! `D3D12Create[Versioned]RootSignatureDeserializer`): their tables are laid
//! out as the console's, and called with its convention. On Linux the title
//! called a SysV table as win64: the first native runs (run-04 to
//! run-09) aborted in `sunset_gpu::root::create`, asked for 0x64006100680053
//! bytes (UTF-16 "Shad") by XboxBvhBuilder.dll (RVA 0xC38B), which had read
//! that size through the host blob's `GetBufferSize` (+0x20).
//!
//! So under `cfg(sunset_linux)` `sunset_gpu::root` gives the title these instead:
//! - blobs of ours: [`blobs`] and [`blob_from_host`] copy the host blob's
//!   bytes and release it; [`blob_of_size`] for `D3D10CreateBlob`;
//! - deserializer shims ([`deserializer`], [`deserializer_from_host`]), whose
//!   win64 methods call the host object's SysV ones. The descriptions they
//!   return are plain data with the same layout either way, owned by the host
//!   object, which the shim keeps until its last release.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION, D3D12_ROOT_SIGNATURE_DESC, D3D12_VERSIONED_ROOT_SIGNATURE_DESC, ID3D12RootSignatureDeserializer,
    ID3D12VersionedRootSignatureDeserializer,
};
use windows_core::{GUID, IUnknown, Interface};

const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;

/// One of our COM objects: its table (IUnknown's methods, then its
/// interface's, all win64), its references, the interface it is besides
/// IUnknown, and its data.
#[repr(C)]
struct Object<T> {
    table: *const c_void,
    refs: AtomicU32,
    id: GUID,
    data: T,
}

type Blob = Object<Bytes>;
type Deserializer = Object<ID3D12RootSignatureDeserializer>;
type VersionedDeserializer = Object<ID3D12VersionedRootSignatureDeserializer>;

/// A blob's bytes, kept as a raw pointer: the title writes through it.
struct Bytes {
    pointer: *mut u8,
    len: usize,
}

impl Bytes {
    fn new(bytes: Box<[u8]>) -> Self {
        let len = bytes.len();
        Bytes { pointer: Box::into_raw(bytes).cast(), len }
    }
}

impl Drop for Bytes {
    fn drop(&mut self) {
        // SAFETY: made by `new` from a boxed slice of `len` bytes.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.pointer, self.len)) });
    }
}

/// IUnknown's methods, the start of every table.
#[repr(C)]
struct Unknown<T> {
    query_interface: unsafe extern "win64" fn(*mut Object<T>, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "win64" fn(*mut Object<T>) -> u32,
    release: unsafe extern "win64" fn(*mut Object<T>) -> u32,
}

impl<T> Unknown<T> {
    const METHODS: Self = Unknown { query_interface: query_interface::<T>, add_ref: add_ref::<T>, release: release::<T> };
}

/// `ID3DBlob`'s table.
#[repr(C)]
struct BlobMethods {
    unknown: Unknown<Bytes>,
    buffer_pointer: unsafe extern "win64" fn(*mut Blob) -> *mut c_void,
    buffer_size: unsafe extern "win64" fn(*mut Blob) -> usize,
}

/// `ID3D12RootSignatureDeserializer`'s table.
#[repr(C)]
struct DeserializerMethods {
    unknown: Unknown<ID3D12RootSignatureDeserializer>,
    desc: unsafe extern "win64" fn(*mut Deserializer) -> *mut D3D12_ROOT_SIGNATURE_DESC,
}

/// `ID3D12VersionedRootSignatureDeserializer`'s table.
#[repr(C)]
struct VersionedDeserializerMethods {
    unknown: Unknown<ID3D12VersionedRootSignatureDeserializer>,
    desc_at_version: unsafe extern "win64" fn(*mut VersionedDeserializer, D3D_ROOT_SIGNATURE_VERSION, *mut *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC) -> i32,
    unconverted_desc: unsafe extern "win64" fn(*mut VersionedDeserializer) -> *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
}

static BLOB: BlobMethods = BlobMethods { unknown: Unknown::METHODS, buffer_pointer, buffer_size };
static DESERIALIZER: DeserializerMethods = DeserializerMethods { unknown: Unknown::METHODS, desc };
static VERSIONED_DESERIALIZER: VersionedDeserializerMethods =
    VersionedDeserializerMethods { unknown: Unknown::METHODS, desc_at_version, unconverted_desc };

fn hand_out<T>(table: *const c_void, id: GUID, data: T) -> *mut c_void {
    Box::into_raw(Box::new(Object { table, refs: AtomicU32::new(1), id, data })).cast()
}

unsafe extern "win64" fn query_interface<T>(this: *mut Object<T>, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: `this` is one of our live objects; the title's interface id
    // (null is answered) and out-pointer.
    unsafe {
        if !iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID || *iid == (*this).id) {
            out.write(std::ptr::null_mut());
            return E_NOINTERFACE;
        }
        add_ref(this);
        out.write(this.cast());
    }
    S_OK
}

unsafe extern "win64" fn add_ref<T>(this: *mut Object<T>) -> u32 {
    // SAFETY: `this` is one of our live objects.
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "win64" fn release<T>(this: *mut Object<T>) -> u32 {
    // SAFETY: `this` is one of our live objects; the last reference drops it,
    // and a shim's host object with it.
    unsafe {
        let left = (*this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this));
        }
        left
    }
}

unsafe extern "win64" fn buffer_pointer(this: *mut Blob) -> *mut c_void {
    // SAFETY: one of our live blobs; its bytes live as long as it does.
    unsafe { (*this).data.pointer.cast() }
}

unsafe extern "win64" fn buffer_size(this: *mut Blob) -> usize {
    // SAFETY: one of our live blobs.
    unsafe { (*this).data.len }
}

unsafe extern "win64" fn desc(this: *mut Deserializer) -> *mut D3D12_ROOT_SIGNATURE_DESC {
    // SAFETY: one of our live shims, which holds the host object.
    unsafe { (*this).data.GetRootSignatureDesc() }
}

unsafe extern "win64" fn desc_at_version(
    this: *mut VersionedDeserializer,
    version: D3D_ROOT_SIGNATURE_VERSION,
    out: *mut *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
) -> i32 {
    // SAFETY: as above; the host's own method with the title's out-pointer,
    // so its result and what it writes are the host's.
    unsafe {
        let host = &(*this).data;
        (host.vtable().GetRootSignatureDescAtVersion)(host.as_raw(), version, out).0
    }
}

unsafe extern "win64" fn unconverted_desc(this: *mut VersionedDeserializer) -> *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
    // SAFETY: as above.
    unsafe { (*this).data.GetUnconvertedRootSignatureDesc() }
}

/// A blob holding `bytes`, with one reference, for the title.
pub fn blob(bytes: &[u8]) -> *mut c_void {
    hand_out((&raw const BLOB).cast(), ID3DBlob::IID, Bytes::new(Box::from(bytes)))
}

/// `D3D10CreateBlob(size)`: `size` zero bytes in a blob for the title;
/// `None` when that much memory cannot be had (`E_OUTOFMEMORY`).
pub fn blob_of_size(size: usize) -> Option<*mut c_void> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).ok()?;
    bytes.resize(size, 0);
    Some(hand_out((&raw const BLOB).cast(), ID3DBlob::IID, Bytes::new(bytes.into_boxed_slice())))
}

/// The title's copy of host blob `host` (null stays null): its bytes in a
/// blob of ours. The host blob is released.
///
/// # Safety
/// `host` is null or a live host `ID3DBlob`, whose reference the caller
/// gives up.
pub unsafe fn blob_from_host(host: *mut c_void) -> *mut c_void {
    if host.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: as the caller says; the reference goes when `host` drops.
    let host = unsafe { ID3DBlob::from_raw(host) };
    // SAFETY: the blob's own buffer, `size` bytes while it lives.
    unsafe {
        let (pointer, size) = (host.GetBufferPointer(), host.GetBufferSize());
        if pointer.is_null() || size == 0 {
            return blob(&[]);
        }
        blob(std::slice::from_raw_parts(pointer.cast::<u8>(), size))
    }
}

/// Calls a host serializer (`serialize(blob, error)`) with out-pointers of
/// ours, then writes the title's: [`blob_from_host`] copies of what it made,
/// null for nothing. The title's null out-pointers stay null for the host,
/// which checks them.
///
/// # Safety
/// `blob` and `error` are null or writable; `serialize` writes a host
/// `ID3DBlob` or nothing through each out-pointer it is given.
pub unsafe fn blobs(blob: *mut *mut c_void, error: *mut *mut c_void, serialize: impl FnOnce(*mut *mut c_void, *mut *mut c_void) -> i32) -> i32 {
    let (mut host_blob, mut host_error) = (std::ptr::null_mut(), std::ptr::null_mut());
    let ours = |title: *mut *mut c_void, host: &mut *mut c_void| if title.is_null() { std::ptr::null_mut() } else { host as *mut _ };
    let hr = serialize(ours(blob, &mut host_blob), ours(error, &mut host_error));
    for (title, host) in [(blob, host_blob), (error, host_error)] {
        if !title.is_null() {
            // SAFETY: as the caller says.
            unsafe { title.write(blob_from_host(host)) };
        }
    }
    hr
}

/// The title's shim over host deserializer `host` (null stays null): an
/// `ID3D12VersionedRootSignatureDeserializer` when `versioned`, else an
/// `ID3D12RootSignatureDeserializer`. The shim owns the host's reference.
///
/// # Safety
/// `host` is null or a live host object of that interface, whose reference
/// the caller gives up.
pub unsafe fn deserializer_from_host(host: *mut c_void, versioned: bool) -> *mut c_void {
    if host.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: as the caller says.
    unsafe {
        if versioned {
            let host = ID3D12VersionedRootSignatureDeserializer::from_raw(host);
            hand_out((&raw const VERSIONED_DESERIALIZER).cast(), ID3D12VersionedRootSignatureDeserializer::IID, host)
        } else {
            let host = ID3D12RootSignatureDeserializer::from_raw(host);
            hand_out((&raw const DESERIALIZER).cast(), ID3D12RootSignatureDeserializer::IID, host)
        }
    }
}

/// Calls a host deserializer factory (`create(out)`) with an out-pointer of
/// ours, then writes the title's: a [`deserializer_from_host`] shim over what
/// it made, null for nothing. A null out-pointer stays null for the host.
///
/// # Safety
/// `out` is null or writable; `create` writes a host deserializer of the
/// `versioned` kind, or nothing, through the out-pointer it is given.
pub unsafe fn deserializer(out: *mut *mut c_void, versioned: bool, create: impl FnOnce(*mut *mut c_void) -> i32) -> i32 {
    let mut host = std::ptr::null_mut();
    let hr = create(if out.is_null() { std::ptr::null_mut() } else { &mut host });
    if !out.is_null() {
        // SAFETY: as the caller says.
        unsafe { out.write(deserializer_from_host(host, versioned)) };
    }
    hr
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use windows::Win32::Graphics::Direct3D12::{
        D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0,
        ID3D12RootSignatureDeserializer_Impl, ID3D12VersionedRootSignatureDeserializer_Impl,
    };
    use windows_core::implement;

    /// Slot `n` of a COM object's table, to call the way the title calls it.
    fn slot<F: Copy>(object: *mut c_void, n: usize) -> F {
        assert_eq!(size_of::<F>(), size_of::<usize>());
        // SAFETY: a live object whose table has slot `n`, of type `F`.
        unsafe { std::mem::transmute_copy(&*(*(object as *const *const usize)).add(n)) }
    }

    type Query = unsafe extern "win64" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
    type Count = unsafe extern "win64" fn(*mut c_void) -> u32;
    type Pointer = unsafe extern "win64" fn(*mut c_void) -> *mut c_void;
    type Size = unsafe extern "win64" fn(*mut c_void) -> usize;
    type Desc = unsafe extern "win64" fn(*mut c_void) -> *mut D3D12_ROOT_SIGNATURE_DESC;
    type AtVersion = unsafe extern "win64" fn(*mut c_void, D3D_ROOT_SIGNATURE_VERSION, *mut *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC) -> i32;
    type Unconverted = unsafe extern "win64" fn(*mut c_void) -> *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC;

    /// A blob's bytes, read through its win64 table (+0x18, +0x20).
    fn title_bytes(blob: *mut c_void) -> Vec<u8> {
        // SAFETY: GetBufferPointer and GetBufferSize of a live blob of ours.
        unsafe {
            let (pointer, size) = (slot::<Pointer>(blob, 3)(blob), slot::<Size>(blob, 4)(blob));
            std::slice::from_raw_parts(pointer.cast::<u8>(), size).to_vec()
        }
    }

    fn title_release(object: *mut c_void) -> u32 {
        // SAFETY: Release of a live object of ours.
        unsafe { slot::<Count>(object, 2)(object) }
    }

    /// A host blob (this crate's `ID3DBlob`, System V) as the title gets it:
    /// the same bytes through win64 calls, with QueryInterface and reference
    /// counting; the host's reference is released.
    #[test]
    fn host_blobs_become_title_blobs() {
        let host = crate::shader::blob(b"RTS0 bytes");
        let probe = host.clone();
        // SAFETY: a live host blob whose reference is given up.
        let title = unsafe { blob_from_host(host.into_raw()) };
        // SAFETY: AddRef then Release of a live host blob count its references.
        let host_refs = unsafe {
            (probe.vtable().base__.AddRef)(probe.as_raw());
            (probe.vtable().base__.Release)(probe.as_raw())
        };
        assert_eq!(host_refs, 1, "only the probe holds the host blob");
        assert_eq!(title_bytes(title), b"RTS0 bytes");
        let mut again = std::ptr::null_mut();
        // SAFETY: QueryInterface as the title calls it.
        assert_eq!(unsafe { slot::<Query>(title, 0)(title, &ID3DBlob::IID, &mut again) }, S_OK);
        assert_eq!(again, title);
        // SAFETY: as above, with an interface a blob is not, then no out-pointer.
        unsafe {
            assert_eq!(slot::<Query>(title, 0)(title, &ID3D12RootSignatureDeserializer::IID, &mut again), E_NOINTERFACE);
            assert!(again.is_null());
            assert_eq!(slot::<Query>(title, 0)(title, &IUnknown::IID, std::ptr::null_mut()), E_POINTER);
        }
        assert_eq!(title_release(title), 1);
        assert_eq!(title_release(title), 0);

        let zeros = blob_of_size(16).unwrap();
        assert_eq!(title_bytes(zeros), [0; 16]);
        assert_eq!(title_release(zeros), 0);
        assert!(blob_of_size(usize::MAX).is_none());
        // SAFETY: null stays null.
        assert!(unsafe { blob_from_host(std::ptr::null_mut()) }.is_null());
    }

    /// The title's out-pointers get our copies of what the host serializer
    /// wrote, and null where it wrote nothing; a null one stays null for the
    /// host.
    #[test]
    fn serializer_out_pointers_are_the_title_s() {
        let (mut blob, mut error) = (std::ptr::dangling_mut::<c_void>(), std::ptr::dangling_mut::<c_void>());
        let serialize = |b: *mut *mut c_void, e: *mut *mut c_void| {
            assert!(!b.is_null() && !e.is_null());
            // SAFETY: the helper's out-pointer.
            unsafe { b.write(crate::shader::blob(b"serialized").into_raw()) };
            S_OK
        };
        // SAFETY: writable out-pointers; the closure writes a host blob.
        assert_eq!(unsafe { blobs(&mut blob, &mut error, serialize) }, S_OK);
        assert_eq!(title_bytes(blob), b"serialized");
        assert!(error.is_null(), "the host wrote no error blob");
        assert_eq!(title_release(blob), 0);

        let failing = |b: *mut *mut c_void, e: *mut *mut c_void| {
            assert!(b.is_null(), "the title's null stays null");
            // SAFETY: the helper's out-pointer.
            unsafe { e.write(crate::shader::blob(b"error text").into_raw()) };
            E_POINTER
        };
        // SAFETY: as above.
        assert_eq!(unsafe { blobs(std::ptr::null_mut(), &mut error, failing) }, E_POINTER);
        assert_eq!(title_bytes(error), b"error text");
        assert_eq!(title_release(error), 0);
    }

    /// A stand-in host deserializer (System V, through `windows`), counted
    /// when it goes.
    #[implement(ID3D12RootSignatureDeserializer, ID3D12VersionedRootSignatureDeserializer)]
    struct Host {
        desc: Box<D3D12_ROOT_SIGNATURE_DESC>,
        versioned: Box<D3D12_VERSIONED_ROOT_SIGNATURE_DESC>,
        gone: &'static AtomicUsize,
    }

    impl Drop for Host {
        fn drop(&mut self) {
            self.gone.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl ID3D12RootSignatureDeserializer_Impl for Host_Impl {
        fn GetRootSignatureDesc(&self) -> *mut D3D12_ROOT_SIGNATURE_DESC {
            (&raw const *self.desc).cast_mut()
        }
    }

    impl ID3D12VersionedRootSignatureDeserializer_Impl for Host_Impl {
        fn GetRootSignatureDescAtVersion(&self, version: D3D_ROOT_SIGNATURE_VERSION) -> windows_core::Result<*mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC> {
            if version != D3D_ROOT_SIGNATURE_VERSION_1_0 {
                return Err(windows_core::Error::from_hresult(windows_core::HRESULT(E_POINTER)));
            }
            Ok((&raw const *self.versioned).cast_mut())
        }
        fn GetUnconvertedRootSignatureDesc(&self) -> *mut D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            (&raw const *self.versioned).cast_mut()
        }
    }

    fn host(gone: &'static AtomicUsize) -> Host {
        let desc = D3D12_ROOT_SIGNATURE_DESC { Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, ..Default::default() };
        let versioned =
            D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_0, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_0: desc } };
        Host { desc: Box::new(desc), versioned: Box::new(versioned), gone }
    }

    /// Shims answer the title's win64 calls with the host's System V
    /// methods, and release the host object with their last reference.
    #[test]
    fn deserializer_shims_forward_to_the_host() {
        static GONE: AtomicUsize = AtomicUsize::new(0);
        let plain: ID3D12RootSignatureDeserializer = host(&GONE).into();
        // SAFETY: a live stand-in.
        let expected = unsafe { plain.GetRootSignatureDesc() };
        let mut out = std::ptr::null_mut();
        // SAFETY: the closure writes a host deserializer of the plain kind.
        let hr = unsafe {
            deserializer(&mut out, false, |o| {
                o.write(plain.into_raw());
                S_OK
            })
        };
        assert_eq!(hr, S_OK);
        // SAFETY: GetRootSignatureDesc as the title calls it.
        assert_eq!(unsafe { slot::<Desc>(out, 3)(out) }, expected);
        let mut again = std::ptr::null_mut();
        // SAFETY: QueryInterface as the title calls it.
        assert_eq!(unsafe { slot::<Query>(out, 0)(out, &ID3D12RootSignatureDeserializer::IID, &mut again) }, S_OK);
        assert_eq!((title_release(again), GONE.load(Ordering::Relaxed)), (1, 0));
        assert_eq!((title_release(out), GONE.load(Ordering::Relaxed)), (0, 1));

        let versioned: ID3D12VersionedRootSignatureDeserializer = host(&GONE).into();
        // SAFETY: a live stand-in.
        let expected = unsafe { versioned.GetUnconvertedRootSignatureDesc() };
        // SAFETY: a live host deserializer of the versioned kind, given up.
        let shim = unsafe { deserializer_from_host(versioned.into_raw(), true) };
        let mut read = std::ptr::null_mut();
        // SAFETY: GetRootSignatureDescAtVersion and
        // GetUnconvertedRootSignatureDesc as the title calls them.
        unsafe {
            assert_eq!(slot::<AtVersion>(shim, 3)(shim, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut read), S_OK);
            assert_eq!(read, expected);
            assert_eq!(slot::<AtVersion>(shim, 3)(shim, D3D_ROOT_SIGNATURE_VERSION(2), &mut read), E_POINTER, "the host's answer");
            assert_eq!(slot::<Unconverted>(shim, 4)(shim), expected);
        }
        assert_eq!((title_release(shim), GONE.load(Ordering::Relaxed)), (0, 2));

        // Nothing made: null written; no out-pointer: none given to the host.
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: the closure writes nothing.
        assert_eq!(unsafe { deserializer(&mut out, true, |_| E_POINTER) }, E_POINTER);
        assert!(out.is_null());
        // SAFETY: as above.
        let hr = unsafe {
            deserializer(std::ptr::null_mut(), true, |o| {
                assert!(o.is_null());
                E_POINTER
            })
        };
        assert_eq!(hr, E_POINTER);
    }

    /// vkd3d-proton's serializer and deserializers, as `sunset_gpu::root`
    /// calls them for the title, answer through win64 tables.
    #[test]
    #[ignore = "needs vkd3d-proton (SUNSET_VKD3D or SUNSET_LIB)"]
    fn vkd3d_proton_s_root_signatures_reach_the_title_as_win64() {
        let desc = D3D12_ROOT_SIGNATURE_DESC { Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, ..Default::default() };
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: writable out-pointers; the host serializer writes blobs.
        let hr = unsafe { blobs(&mut blob, &mut error, |b, e| crate::d3d12::serialize_root_signature(&desc, D3D_ROOT_SIGNATURE_VERSION_1_0, b, e).0) };
        assert_eq!(hr, S_OK);
        assert!(error.is_null());
        let bytes = title_bytes(blob);
        assert_eq!(&bytes[..4], b"DXBC");
        type Create = extern "system" fn(*const c_void, usize, *const GUID, *mut *mut c_void) -> windows_core::HRESULT;
        for versioned in [false, true] {
            let (create, iid): (Create, _) = if versioned {
                (crate::d3d12::D3D12CreateVersionedRootSignatureDeserializer, ID3D12VersionedRootSignatureDeserializer::IID)
            } else {
                (crate::d3d12::create_root_signature_deserializer, ID3D12RootSignatureDeserializer::IID)
            };
            let mut out = std::ptr::null_mut();
            // SAFETY: the host factory writes a deserializer of that kind.
            let hr = unsafe { deserializer(&mut out, versioned, |o| create(bytes.as_ptr().cast(), bytes.len(), &iid, o).0) };
            assert_eq!(hr, S_OK);
            // SAFETY: slot 3 as the title calls it; the description lives as
            // long as the shim.
            let flags = unsafe {
                if versioned {
                    let mut read = std::ptr::null_mut();
                    assert_eq!(slot::<AtVersion>(out, 3)(out, D3D_ROOT_SIGNATURE_VERSION_1_0, &mut read), S_OK);
                    (*read).Anonymous.Desc_1_0.Flags
                } else {
                    (*slot::<Desc>(out, 3)(out)).Flags
                }
            };
            assert_eq!(flags, D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT);
            assert_eq!(title_release(out), 0);
        }
        assert_eq!(title_release(blob), 0);
    }
}
