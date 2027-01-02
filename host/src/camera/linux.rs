//! Linux V4L2 camera backend using `libc` ioctl/mmap (no extra crates).
use super::{choose_size, nv12_to_nv21, uyvy_to_nv21, yuyv_to_nv21, Backend};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use tinydroid_core::fw::camera::CamInfo;

// Linux videodev2.h constants (stable kernel ABI).
const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FRMSIZE_TYPE_DISCRETE: u32 = 1;
const V4L2_FRMSIZE_TYPE_STEPWISE: u32 = 2;
const V4L2_CID_FOCUS_AUTO: u32 = 0x009a_090c;
const V4L2_PIX_FMT_YUYV: u32 = u32::from_le_bytes(*b"YUYV");
const V4L2_PIX_FMT_UYVY: u32 = u32::from_le_bytes(*b"UYVY");
const V4L2_PIX_FMT_NV12: u32 = u32::from_le_bytes(*b"NV12");

const VIDIOC_QUERYCAP: libc::c_ulong = 0x8068_5600;
const VIDIOC_S_FMT: libc::c_ulong = 0xc0d0_5605;
const VIDIOC_REQBUFS: libc::c_ulong = 0xc014_5608;
const VIDIOC_QUERYBUF: libc::c_ulong = 0xc058_5609;
const VIDIOC_QBUF: libc::c_ulong = 0xc058_560f;
const VIDIOC_DQBUF: libc::c_ulong = 0xc058_5611;
const VIDIOC_STREAMON: libc::c_ulong = 0x4004_5612;
const VIDIOC_STREAMOFF: libc::c_ulong = 0x4004_5613;
const VIDIOC_S_PARM: libc::c_ulong = 0xc0cc_5616;
const VIDIOC_QUERYCTRL: libc::c_ulong = 0xc044_5624;
const VIDIOC_ENUM_FRAMESIZES: libc::c_ulong = 0xc02c_564a;

#[repr(C)]
struct V4l2Cap { driver: [u8; 16], card: [u8; 32], bus_info: [u8; 32], version: u32, capabilities: u32, device_caps: u32, reserved: [u32; 3] }
#[repr(C)]
struct V4l2FrmSize { index: u32, pixel_format: u32, kind: u32, data: [u32; 6], reserved: [u32; 2] }
#[repr(C)]
struct V4l2PixFmt { width: u32, height: u32, pixelformat: u32, field: u32, bytesperline: u32, sizeimage: u32, colorspace: u32, priv_: u32, flags: u32, enc: u32, quant: u32, xfer: u32 }
#[repr(C)]
struct V4l2Format { kind: u32, _pad: u32, pix: V4l2PixFmt, _rest: [u8; 200 - std::mem::size_of::<V4l2PixFmt>()] }
#[repr(C)]
struct V4l2ReqBufs { count: u32, kind: u32, memory: u32, capabilities: u32, reserved: [u32; 1] }
#[repr(C)]
struct V4l2Buffer { index: u32, kind: u32, bytesused: u32, flags: u32, field: u32, ts_sec: i64, ts_usec: i64, timecode: [u32; 4], sequence: u32, memory: u32, m_offset: u32, _m_pad: u32, length: u32, reserved2: u32, request_fd: i32 }
#[repr(C)]
struct V4l2StreamParm { kind: u32, capability: u32, capturemode: u32, tpf_num: u32, tpf_den: u32, extendedmode: u32, readbuffers: u32, reserved: [u32; 4], _pad: [u8; 160] }
#[repr(C)]
struct V4l2QueryCtrl { id: u32, kind: u32, name: [u8; 32], min: i32, max: i32, step: i32, default: i32, flags: u32, reserved: [u32; 2] }

struct Slot { seq: u64, w: u32, h: u32, pts: i64, data: Vec<u8>, err: Option<String> }
struct MappedBuf { ptr: *mut libc::c_void, len: usize }
unsafe impl Send for MappedBuf {}

struct CaptureState {
    fd: i32,
    w: u32,
    h: u32,
    stride: usize,
    pixfmt: u32,
    bufs: Vec<MappedBuf>,
    stop: Arc<AtomicBool>,
    slot: Arc<Mutex<Slot>>,
    thread: Option<JoinHandle<()>>,
}

fn c_str(b: &[u8]) -> String {
    let end = b.iter().position(|x| *x == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn open_dev(idx: u32) -> Result<i32, String> {
    let path = CString::new(format!("/dev/video{idx}")).map_err(|_| "invalid path")?;
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK) };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::EACCES) | Some(libc::EPERM) => "camera permission denied".into(),
            Some(libc::EBUSY) => "camera busy".into(),
            _ => format!("camera unavailable: {e}"),
        });
    }
    Ok(fd)
}

fn enum_sizes(fd: i32, pixfmt: u32) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for i in 0..64 {
        let mut fs: V4l2FrmSize = unsafe { std::mem::zeroed() };
        fs.index = i;
        fs.pixel_format = pixfmt;
        if unsafe { libc::ioctl(fd, VIDIOC_ENUM_FRAMESIZES, &mut fs) } != 0 { break; }
        match fs.kind {
            V4L2_FRMSIZE_TYPE_DISCRETE => {
                let (w, h) = (fs.data[0], fs.data[1]);
                if w >= 16 && h >= 16 && w & 1 == 0 && h & 1 == 0 { out.push((w, h)); }
            }
            V4L2_FRMSIZE_TYPE_STEPWISE => {
                let (min_w, max_w, min_h, max_h) = (fs.data[0], fs.data[1], fs.data[3], fs.data[4]);
                for (w, h) in [(640, 480), (1280, 720)] {
                    if w >= min_w && w <= max_w && h >= min_h && h <= max_h { out.push((w, h)); }
                }
                break;
            }
            _ => {}
        }
    }
    out.sort_by_key(|(w, h)| (*w * *h, *w));
    out.dedup();
    out
}

pub struct V4l2Backend {
    active: Option<(u32, CaptureState)>,
    seen_seq: u64,
}

impl V4l2Backend {
    pub fn new() -> V4l2Backend { V4l2Backend { active: None, seen_seq: 0 } }
}

impl Backend for V4l2Backend {
    fn enumerate(&mut self) -> Vec<CamInfo> {
        let mut out = Vec::new();
        for idx in 0..32u32 {
            let Ok(fd) = open_dev(idx) else { continue };
            let mut cap: V4l2Cap = unsafe { std::mem::zeroed() };
            let ok = unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP, &mut cap) } == 0;
            let flags = if cap.device_caps != 0 { cap.device_caps } else { cap.capabilities };
            if ok && (flags & V4L2_CAP_VIDEO_CAPTURE != 0) && (flags & V4L2_CAP_STREAMING != 0) {
                let mut sizes = Vec::new();
                for fmt in [V4L2_PIX_FMT_NV12, V4L2_PIX_FMT_YUYV, V4L2_PIX_FMT_UYVY] {
                    sizes = enum_sizes(fd, fmt);
                    if !sizes.is_empty() { break; }
                }
                let mut qc: V4l2QueryCtrl = unsafe { std::mem::zeroed() };
                qc.id = V4L2_CID_FOCUS_AUTO;
                let autofocus = unsafe { libc::ioctl(fd, VIDIOC_QUERYCTRL, &mut qc) } == 0;
                out.push(CamInfo { id: idx, name: c_str(&cap.card), front: true, orientation: 0, sizes, max_fps: 30, autofocus });
            }
            unsafe { libc::close(fd); }
        }
        out
    }

    fn open(&mut self, id: u32, req_w: u32, req_h: u32, req_fps: u32) -> Result<(u32, u32, u32), String> {
        self.close(id);
        let fd = open_dev(id)?;
        let mut chosen = None;
        for fmt in [V4L2_PIX_FMT_NV12, V4L2_PIX_FMT_YUYV, V4L2_PIX_FMT_UYVY] {
            let sizes = enum_sizes(fd, fmt);
            let (tw, th) = choose_size(&sizes, req_w, req_h);
            let mut f: V4l2Format = unsafe { std::mem::zeroed() };
            f.kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            f.pix.width = tw;
            f.pix.height = th;
            f.pix.pixelformat = fmt;
            if unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &mut f) } == 0 && f.pix.pixelformat == fmt {
                chosen = Some((f.pix.width, f.pix.height, f.pix.bytesperline as usize, fmt));
                break;
            }
        }
        let Some((w, h, stride, pixfmt)) = chosen else {
            unsafe { libc::close(fd); }
            return Err("no supported video format".into());
        };
        let fps = req_fps.clamp(1, 30);
        let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
        parm.kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        parm.tpf_num = 1;
        parm.tpf_den = fps;
        let _ = unsafe { libc::ioctl(fd, VIDIOC_S_PARM, &mut parm) };

        let mut req: V4l2ReqBufs = unsafe { std::mem::zeroed() };
        req.count = 3;
        req.kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        if unsafe { libc::ioctl(fd, VIDIOC_REQBUFS, &mut req) } != 0 || req.count == 0 {
            unsafe { libc::close(fd); }
            return Err("cannot allocate video buffers".into());
        }
        let mut bufs = Vec::with_capacity(req.count as usize);
        for i in 0..req.count {
            let mut vb: V4l2Buffer = unsafe { std::mem::zeroed() };
            vb.index = i;
            vb.kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            vb.memory = V4L2_MEMORY_MMAP;
            if unsafe { libc::ioctl(fd, VIDIOC_QUERYBUF, &mut vb) } != 0 { continue; }
            let ptr = unsafe { libc::mmap(std::ptr::null_mut(), vb.length as usize, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, vb.m_offset as libc::off_t) };
            if ptr != libc::MAP_FAILED { bufs.push(MappedBuf { ptr, len: vb.length as usize }); }
        }
        if bufs.is_empty() {
            unsafe { libc::close(fd); }
            return Err("cannot map video buffers".into());
        }
        self.seen_seq = 0;
        self.active = Some((id, CaptureState {
            fd, w, h, stride, pixfmt, bufs,
            stop: Arc::new(AtomicBool::new(false)),
            slot: Arc::new(Mutex::new(Slot { seq: 0, w, h, pts: 0, data: Vec::new(), err: None })),
            thread: None,
        }));
        Ok((w, h, fps))
    }

    fn start(&mut self, id: u32) -> Result<(), String> {
        let Some((_, st)) = self.active.as_mut().filter(|(oid, _)| *oid == id) else { return Err("camera not open".into()); };
        if st.thread.is_some() { return Ok(()); }
        for i in 0..st.bufs.len() {
            let mut vb: V4l2Buffer = unsafe { std::mem::zeroed() };
            vb.index = i as u32;
            vb.kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            vb.memory = V4L2_MEMORY_MMAP;
            if unsafe { libc::ioctl(st.fd, VIDIOC_QBUF, &mut vb) } != 0 { return Err("failed to queue buffer".into()); }
        }
        let kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        if unsafe { libc::ioctl(st.fd, VIDIOC_STREAMON, &kind) } != 0 { return Err("camera failed to start".into()); }
        let (fd, w, h, stride, pixfmt) = (st.fd, st.w as usize, st.h as usize, st.stride, st.pixfmt);
        let ptrs: Vec<(usize, usize)> = st.bufs.iter().map(|b| (b.ptr as usize, b.len)).collect();
        let stop = st.stop.clone();
        let slot = st.slot.clone();
        stop.store(false, Ordering::Relaxed);
        st.thread = Some(thread::spawn(move || {
            let mut scratch = Vec::with_capacity(w * h * 3 / 2);
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            while !stop.load(Ordering::Relaxed) {
                let pr = unsafe { libc::poll(&mut pfd, 1, 50) };
                if pr < 0 { break; }
                if pr == 0 { continue; }
                let mut vb: V4l2Buffer = unsafe { std::mem::zeroed() };
                vb.kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
                vb.memory = V4L2_MEMORY_MMAP;
                if unsafe { libc::ioctl(fd, VIDIOC_DQBUF, &mut vb) } != 0 {
                    let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if e == libc::EAGAIN { continue; }
                    if let Ok(mut s) = slot.lock() { s.err = Some("device disconnected".into()); }
                    break;
                }
                if let Some(&(p, len)) = ptrs.get(vb.index as usize) {
                    let raw = unsafe { std::slice::from_raw_parts(p as *const u8, (vb.bytesused as usize).min(len)) };
                    match pixfmt {
                        V4L2_PIX_FMT_NV12 => {
                            let y_len = stride * h;
                            if raw.len() >= y_len { nv12_to_nv21(&raw[..y_len], stride, &raw[y_len..], stride, w, h, &mut scratch); }
                        }
                        V4L2_PIX_FMT_UYVY => uyvy_to_nv21(raw, stride.max(w * 2), w, h, &mut scratch),
                        _ => yuyv_to_nv21(raw, stride.max(w * 2), w, h, &mut scratch),
                    }
                    let pts = vb.ts_sec.saturating_mul(1_000_000_000).saturating_add(vb.ts_usec.saturating_mul(1_000));
                    if let Ok(mut s) = slot.try_lock() {
                        std::mem::swap(&mut s.data, &mut scratch);
                        s.w = w as u32;
                        s.h = h as u32;
                        s.pts = pts;
                        s.seq += 1;
                    }
                }
                let _ = unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut vb) };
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
        let kind = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        unsafe { libc::ioctl(st.fd, VIDIOC_STREAMOFF, &kind); }
    }

    fn close(&mut self, id: u32) {
        self.stop(id);
        if let Some((_, st)) = self.active.take() {
            for b in st.bufs { unsafe { libc::munmap(b.ptr, b.len); } }
            unsafe { libc::close(st.fd); }
        }
    }
}

impl Drop for V4l2Backend {
    fn drop(&mut self) {
        if let Some((id, _)) = &self.active { let id = *id; self.close(id); }
    }
}
