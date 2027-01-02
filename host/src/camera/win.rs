//! Windows Media Foundation camera backend (dynamic COM FFI, zero extra crates).
//! Libraries are loaded lazily only after explicit camera opt-in.
use super::{nv12_to_nv21, yuyv_to_nv21, Backend};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use tinydroid_core::fw::camera::CamInfo;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid { d1: u32, d2: u16, d3: u16, d4: [u8; 8] }

// Standard Media Foundation GUIDs (mfapi.h / mfobjects.h / mfreadwrite.h).
const MF_DEVSOURCE_ATTR_SOURCE_TYPE: Guid = Guid { d1: 0xc60a_c5fe, d2: 0x252a, d3: 0x478f, d4: [0xa0, 0xef, 0xbc, 0x8f, 0xa5, 0xf7, 0xca, 0xd3] };
const MF_DEVSOURCE_ATTR_VIDCAP: Guid = Guid { d1: 0x8ac3_587a, d2: 0x4ae7, d3: 0x42d8, d4: [0x99, 0xe0, 0x0a, 0x60, 0x13, 0xee, 0xf9, 0x0f] };
const MF_DEVSOURCE_ATTR_FRIENDLY_NAME: Guid = Guid { d1: 0x60d0_e559, d2: 0x52f8, d3: 0x4fa2, d4: [0xbb, 0xce, 0xac, 0xdb, 0x34, 0xa8, 0xec, 0x01] };
const MF_MT_MAJOR_TYPE: Guid = Guid { d1: 0x48eb_a18e, d2: 0xf8c9, d3: 0x4687, d4: [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f] };
const MF_MT_SUBTYPE: Guid = Guid { d1: 0xf7e3_4c9a, d2: 0x42e8, d3: 0x4714, d4: [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5] };
const MF_MT_FRAME_SIZE: Guid = Guid { d1: 0x1652_c33d, d2: 0xd6b2, d3: 0x4012, d4: [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d] };
const MF_MT_FRAME_RATE: Guid = Guid { d1: 0xc459_a2e8, d2: 0x3d2c, d3: 0x4e44, d4: [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0] };
const MF_MEDIA_TYPE_VIDEO: Guid = Guid { d1: 0x7364_6976, d2: 0x0000, d3: 0x0010, d4: [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71] };
const MF_VIDEO_FORMAT_NV12: Guid = Guid { d1: 0x3231_564e, d2: 0x0000, d3: 0x0010, d4: [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71] };
const MF_VIDEO_FORMAT_YUY2: Guid = Guid { d1: 0x3259_5559, d2: 0x0000, d3: 0x0010, d4: [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71] };
const IID_IMF_MEDIA_SOURCE: Guid = Guid { d1: 0x279a_808d, d2: 0xaec7, d3: 0x40c8, d4: [0x9c, 0x6b, 0xa6, 0xb4, 0x92, 0xc7, 0x8a, 0x66] };

const MF_VERSION: u32 = 0x0002_0070;
const MF_FIRST_VIDEO_STREAM: u32 = 0xffff_fffc;
const E_ACCESSDENIED: i32 = 0x8007_0005u32 as i32;
const MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED: i32 = 0xc00d_3ea2u32 as i32;

extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(h: *mut c_void, name: *const u8) -> *const c_void;
}

type FnCoInit = unsafe extern "system" fn(*mut c_void, u32) -> i32;
type FnCoTaskMemFree = unsafe extern "system" fn(*mut c_void);
type FnMfStartup = unsafe extern "system" fn(u32, u32) -> i32;
type FnMfShutdown = unsafe extern "system" fn() -> i32;
type FnMfCreateAttrs = unsafe extern "system" fn(*mut *mut c_void, u32) -> i32;
type FnMfCreateMediaType = unsafe extern "system" fn(*mut *mut c_void) -> i32;
type FnMfEnumDeviceSources = unsafe extern "system" fn(*mut c_void, *mut *mut *mut c_void, *mut u32) -> i32;
type FnMfCreateSourceReader = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> i32;

struct MfApi {
    co_init: FnCoInit,
    co_free: FnCoTaskMemFree,
    startup: FnMfStartup,
    shutdown: FnMfShutdown,
    create_attrs: FnMfCreateAttrs,
    create_mt: FnMfCreateMediaType,
    enum_devs: FnMfEnumDeviceSources,
    create_reader: FnMfCreateSourceReader,
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

fn load_mf() -> Result<MfApi, String> {
    unsafe {
        let ole = LoadLibraryW(wide("ole32.dll").as_ptr());
        let plat = LoadLibraryW(wide("mfplat.dll").as_ptr());
        let mf = LoadLibraryW(wide("mf.dll").as_ptr());
        let rw = LoadLibraryW(wide("mfreadwrite.dll").as_ptr());
        if ole.is_null() || plat.is_null() || mf.is_null() || rw.is_null() {
            return Err("Media Foundation unavailable".into());
        }
        macro_rules! sym {
            ($lib:expr, $name:expr, $ty:ty) => {{
                let p = GetProcAddress($lib, concat!($name, "\0").as_ptr());
                if p.is_null() { return Err(concat!("missing ", $name).into()); }
                std::mem::transmute::<*const c_void, $ty>(p)
            }};
        }
        Ok(MfApi {
            co_init: sym!(ole, "CoInitializeEx", FnCoInit),
            co_free: sym!(ole, "CoTaskMemFree", FnCoTaskMemFree),
            startup: sym!(plat, "MFStartup", FnMfStartup),
            shutdown: sym!(plat, "MFShutdown", FnMfShutdown),
            create_attrs: sym!(plat, "MFCreateAttributes", FnMfCreateAttrs),
            create_mt: sym!(plat, "MFCreateMediaType", FnMfCreateMediaType),
            enum_devs: sym!(mf, "MFEnumDeviceSources", FnMfEnumDeviceSources),
            create_reader: sym!(rw, "MFCreateSourceReaderFromMediaSource", FnMfCreateSourceReader),
        })
    }
}

#[inline]
unsafe fn vtbl(obj: *mut c_void, idx: usize) -> *const c_void {
    let table = *(obj as *const *const *const c_void);
    *table.add(idx)
}

#[inline]
unsafe fn com_release(obj: *mut c_void) {
    if obj.is_null() { return; }
    let f: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(vtbl(obj, 2));
    f(obj);
}

unsafe fn set_guid(attrs: *mut c_void, key: &Guid, val: &Guid) -> i32 {
    let f: unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> i32 = std::mem::transmute(vtbl(attrs, 24));
    f(attrs, key, val)
}

unsafe fn set_u64(attrs: *mut c_void, key: &Guid, val: u64) -> i32 {
    let f: unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> i32 = std::mem::transmute(vtbl(attrs, 22));
    f(attrs, key, val)
}

unsafe fn get_friendly_name(act: *mut c_void, co_free: FnCoTaskMemFree) -> String {
    let mut ptr: *mut u16 = std::ptr::null_mut();
    let mut len: u32 = 0;
    let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut u16, *mut u32) -> i32 = std::mem::transmute(vtbl(act, 13));
    if f(act, &MF_DEVSOURCE_ATTR_FRIENDLY_NAME, &mut ptr, &mut len) == 0 && !ptr.is_null() {
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len as usize));
        co_free(ptr as *mut c_void);
        return s;
    }
    "Camera".into()
}

struct Slot { seq: u64, w: u32, h: u32, pts: i64, data: Vec<u8>, err: Option<String> }

struct Active {
    w: u32,
    h: u32,
    fps: u32,
    stop: Arc<AtomicBool>,
    slot: Arc<Mutex<Slot>>,
    thread: Option<JoinHandle<()>>,
    reader_addr: usize,
}

pub struct MfBackend {
    api: Option<MfApi>,
    active: Option<(u32, Active)>,
    seen_seq: u64,
}

impl MfBackend {
    pub fn new() -> MfBackend { MfBackend { api: None, active: None, seen_seq: 0 } }
    fn ensure_api(&mut self) -> Result<&MfApi, String> {
        if self.api.is_none() {
            let api = load_mf()?;
            unsafe {
                let _ = (api.co_init)(std::ptr::null_mut(), 0);
                let hr = (api.startup)(MF_VERSION, 0);
                if hr < 0 { return Err(format!("MFStartup failed: {hr:#x}")); }
            }
            self.api = Some(api);
        }
        Ok(self.api.as_ref().unwrap())
    }
    unsafe fn enum_activates(&mut self) -> Result<(*mut *mut c_void, u32), String> {
        let api = self.ensure_api()?;
        let mut attrs: *mut c_void = std::ptr::null_mut();
        if (api.create_attrs)(&mut attrs, 1) < 0 { return Err("MFCreateAttributes failed".into()); }
        let _ = set_guid(attrs, &MF_DEVSOURCE_ATTR_SOURCE_TYPE, &MF_DEVSOURCE_ATTR_VIDCAP);
        let mut list: *mut *mut c_void = std::ptr::null_mut();
        let mut count: u32 = 0;
        let hr = (api.enum_devs)(attrs, &mut list, &mut count);
        com_release(attrs);
        if hr == E_ACCESSDENIED { return Err("camera permission denied".into()); }
        if hr < 0 { return Err(format!("camera enumeration failed: {hr:#x}")); }
        Ok((list, count))
    }
}

impl Backend for MfBackend {
    fn enumerate(&mut self) -> Vec<CamInfo> {
        let Ok((list, count)) = (unsafe { self.enum_activates() }) else { return vec![] };
        let co_free = self.api.as_ref().unwrap().co_free;
        let mut out = Vec::with_capacity(count as usize);
        unsafe {
            for i in 0..count as usize {
                let act = *list.add(i);
                let name = get_friendly_name(act, co_free);
                com_release(act);
                out.push(CamInfo {
                    id: i as u32,
                    name,
                    front: true,
                    orientation: 0,
                    sizes: vec![(640, 480), (1280, 720)],
                    max_fps: 30,
                    autofocus: false,
                });
            }
            co_free(list as *mut c_void);
        }
        out
    }

    fn open(&mut self, id: u32, req_w: u32, req_h: u32, req_fps: u32) -> Result<(u32, u32, u32), String> {
        self.close(id);
        let (list, count) = unsafe { self.enum_activates() }?;
        let co_free = self.api.as_ref().unwrap().co_free;
        let create_mt = self.api.as_ref().unwrap().create_mt;
        let create_reader = self.api.as_ref().unwrap().create_reader;
        if id >= count {
            unsafe {
                for i in 0..count as usize { com_release(*list.add(i)); }
                co_free(list as *mut c_void);
            }
            return Err("camera unavailable".into());
        }
        let mut source: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            let act = *list.add(id as usize);
            let activate: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 = std::mem::transmute(vtbl(act, 33));
            let hr = activate(act, &IID_IMF_MEDIA_SOURCE, &mut source);
            for i in 0..count as usize { com_release(*list.add(i)); }
            co_free(list as *mut c_void);
            hr
        };
        if hr == E_ACCESSDENIED { return Err("camera permission denied".into()); }
        if hr < 0 || source.is_null() { return Err("camera busy or unavailable".into()); }

        let mut reader: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { create_reader(source, std::ptr::null_mut(), &mut reader) };
        unsafe { com_release(source); }
        if hr < 0 || reader.is_null() { return Err("cannot create source reader".into()); }

        let (w, h, fps) = (req_w.max(16) & !1, req_h.max(16) & !1, req_fps.clamp(1, 30));
        let mut mt: *mut c_void = std::ptr::null_mut();
        if unsafe { create_mt(&mut mt) } >= 0 && !mt.is_null() {
            unsafe {
                set_guid(mt, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
                set_guid(mt, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_NV12);
                set_u64(mt, &MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64);
                set_u64(mt, &MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1);
                let set_cur: unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut c_void) -> i32 = std::mem::transmute(vtbl(reader, 7));
                if set_cur(reader, MF_FIRST_VIDEO_STREAM, std::ptr::null_mut(), mt) < 0 {
                    set_guid(mt, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_YUY2);
                    let _ = set_cur(reader, MF_FIRST_VIDEO_STREAM, std::ptr::null_mut(), mt);
                }
                com_release(mt);
            }
        }
        self.seen_seq = 0;
        self.active = Some((id, Active {
            w, h, fps,
            stop: Arc::new(AtomicBool::new(false)),
            slot: Arc::new(Mutex::new(Slot { seq: 0, w, h, pts: 0, data: Vec::new(), err: None })),
            thread: None,
            reader_addr: reader as usize,
        }));
        Ok((w, h, fps))
    }

    fn start(&mut self, id: u32) -> Result<(), String> {
        let Some((_, st)) = self.active.as_mut().filter(|(oid, _)| *oid == id) else { return Err("camera not open".into()); };
        if st.thread.is_some() { return Ok(()); }
        let (reader_addr, w, h, stop, slot) = (st.reader_addr, st.w as usize, st.h as usize, st.stop.clone(), st.slot.clone());
        stop.store(false, Ordering::Relaxed);
        st.thread = Some(thread::spawn(move || unsafe {
            let reader = reader_addr as *mut c_void;
            let read_sample: unsafe extern "system" fn(*mut c_void, u32, u32, *mut u32, *mut u32, *mut i64, *mut *mut c_void) -> i32 = std::mem::transmute(vtbl(reader, 9));
            let mut scratch = Vec::with_capacity(w * h * 3 / 2);
            while !stop.load(Ordering::Relaxed) {
                let (mut idx, mut flags, mut ts, mut sample) = (0u32, 0u32, 0i64, std::ptr::null_mut::<c_void>());
                let hr = read_sample(reader, MF_FIRST_VIDEO_STREAM, 0, &mut idx, &mut flags, &mut ts, &mut sample);
                if hr == MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED || hr < 0 {
                    if let Ok(mut s) = slot.lock() { s.err = Some("device disconnected".into()); }
                    break;
                }
                if sample.is_null() { continue; }
                let mut buf: *mut c_void = std::ptr::null_mut();
                let to_contig: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(vtbl(sample, 41));
                if to_contig(sample, &mut buf) >= 0 && !buf.is_null() {
                    let (mut ptr, mut max_len, mut cur_len) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
                    let lock_fn: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 = std::mem::transmute(vtbl(buf, 3));
                    let unlock_fn: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(vtbl(buf, 4));
                    if lock_fn(buf, &mut ptr, &mut max_len, &mut cur_len) >= 0 && !ptr.is_null() {
                        let raw = std::slice::from_raw_parts(ptr, cur_len as usize);
                        let nv12_len = w * h * 3 / 2;
                        if raw.len() == nv12_len {
                            nv12_to_nv21(&raw[..w * h], w, &raw[w * h..], w, w, h, &mut scratch);
                        } else if raw.len() >= w * h * 2 {
                            yuyv_to_nv21(raw, w * 2, w, h, &mut scratch);
                        }
                        let _ = unlock_fn(buf);
                        if !scratch.is_empty() {
                            if let Ok(mut s) = slot.try_lock() {
                                std::mem::swap(&mut s.data, &mut scratch);
                                s.w = w as u32;
                                s.h = h as u32;
                                s.pts = ts.saturating_mul(100);
                                s.seq += 1;
                            }
                        }
                    }
                    com_release(buf);
                }
                com_release(sample);
            }
        }));
        Ok(())
    }

    fn pull(&mut self, id: u32, dst: &mut Vec<u8>) -> Result<Option<(u32, u32, i64)>, String> {
        let Some((_, st)) = self.active.as_ref().filter(|(oid, _)| *oid == id) else { return Ok(None); };
        let Ok(s) = st.slot.try_lock() else { return Ok(None); };
        if let Some(e) = &s.err { return Err(e.clone()); }
        if s.seq == self.seen_seq || s.data.is_empty() { return Ok(None); }
        if dst.len() != s.data.len() { dst.resize(s.data.len(), 0); }
        dst.copy_from_slice(&s.data);
        self.seen_seq = s.seq;
        Ok(Some((s.w, s.h, s.pts)))
    }

    fn stop(&mut self, id: u32) {
        let Some((_, st)) = self.active.as_mut().filter(|(oid, _)| *oid == id) else { return };
        st.stop.store(true, Ordering::Relaxed);
        if let Some(t) = st.thread.take() { let _ = t.join(); }
    }

    fn close(&mut self, id: u32) {
        self.stop(id);
        if let Some((_, st)) = self.active.take() {
            if st.reader_addr != 0 { unsafe { com_release(st.reader_addr as *mut c_void); } }
        }
    }
}

impl Drop for MfBackend {
    fn drop(&mut self) {
        if let Some((id, _)) = &self.active { let id = *id; self.close(id); }
        if let Some(api) = self.api.take() { unsafe { let _ = (api.shutdown)(); } }
    }
}
