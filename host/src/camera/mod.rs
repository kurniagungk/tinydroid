//! Shared host camera interface and opt-in gate.
//! Platform backends live in `mac`, `win`, `linux`, and `stub`.
use tinydroid_core::fw::camera::CamInfo;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod stub;

/// Native webcam backend implemented per operating system.
pub trait Backend: Send {
    fn enumerate(&mut self) -> Vec<CamInfo>;
    fn open(&mut self, id: u32, w: u32, h: u32, fps: u32) -> Result<(u32, u32, u32), String>;
    fn start(&mut self, id: u32) -> Result<(), String>;
    /// Non-blocking pull of the latest NV21 frame into `dst`.
    /// Returns `Ok(Some((w, h, pts_ns)))` when a new frame arrived.
    fn pull(&mut self, id: u32, dst: &mut Vec<u8>) -> Result<Option<(u32, u32, i64)>, String>;
    fn stop(&mut self, id: u32);
    fn close(&mut self, id: u32);
}

fn default_backend() -> Box<dyn Backend> {
    #[cfg(target_os = "macos")]
    { return Box::new(mac::AvBackend::new()); }
    #[cfg(windows)]
    { return Box::new(win::MfBackend::new()); }
    #[cfg(target_os = "linux")]
    { return Box::new(linux::V4l2Backend::new()); }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    { return Box::new(stub::StubBackend); }
}

/// Host camera wrapper enforcing explicit opt-in and automatic release on drop.
pub struct CameraHost {
    enabled: bool,
    backend: Option<Box<dyn Backend>>,
    active: Option<u32>,
}

impl CameraHost {
    pub fn new(enabled: bool) -> CameraHost {
        CameraHost { enabled, backend: None, active: None }
    }
    #[cfg(test)]
    pub fn with_backend(enabled: bool, backend: Box<dyn Backend>) -> CameraHost {
        CameraHost { enabled, backend: Some(backend), active: None }
    }
    pub fn is_enabled(&self) -> bool { self.enabled }
    pub fn set_enabled(&mut self, on: bool) {
        if self.enabled == on { return; }
        if !on { self.shutdown(); }
        self.enabled = on;
    }
    fn backend(&mut self) -> &mut dyn Backend {
        self.backend.get_or_insert_with(default_backend).as_mut()
    }
    pub fn cameras(&mut self) -> Vec<CamInfo> {
        if !self.enabled { return vec![]; }
        self.backend().enumerate()
    }
    pub fn open(&mut self, id: u32, w: u32, h: u32, fps: u32) -> Result<(u32, u32, u32), String> {
        if !self.enabled { return Err("camera disabled".into()); }
        let res = self.backend().open(id, w, h, fps.clamp(1, 30))?;
        self.active = Some(id);
        Ok(res)
    }
    pub fn start(&mut self, id: u32) -> Result<(), String> {
        if !self.enabled { return Err("camera disabled".into()); }
        self.backend().start(id)
    }
    pub fn pull(&mut self, id: u32, dst: &mut Vec<u8>) -> Result<Option<(u32, u32, i64)>, String> {
        if !self.enabled { return Ok(None); }
        self.backend().pull(id, dst)
    }
    pub fn stop(&mut self, id: u32) {
        if let Some(b) = self.backend.as_deref_mut() { b.stop(id); }
    }
    pub fn close(&mut self, id: u32) {
        if let Some(b) = self.backend.as_deref_mut() { b.close(id); }
        if self.active == Some(id) { self.active = None; }
    }
    pub fn shutdown(&mut self) {
        if let Some(id) = self.active.take() {
            if let Some(b) = self.backend.as_deref_mut() { b.stop(id); b.close(id); }
        }
    }
}

impl Drop for CameraHost {
    fn drop(&mut self) { self.shutdown(); }
}

/// Prepare `dst` for an NV21 frame of size `(w, h)` reusing existing allocation when possible.
#[inline]
pub fn nv21_buf(w: usize, h: usize, dst: &mut Vec<u8>) -> usize {
    let n = w * h * 3 / 2;
    if dst.len() != n { dst.resize(n, 0); }
    n
}

/// Convert bi-planar NV12 (Y + interleaved U,V) to NV21 (Y + interleaved V,U) reusing `dst`.
pub fn nv12_to_nv21(y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize, w: usize, h: usize, dst: &mut Vec<u8>) {
    let (w, h) = (w & !1, h & !1);
    if w == 0 || h == 0 { dst.clear(); return; }
    nv21_buf(w, h, dst);
    let y_len = w * h;
    for row in 0..h {
        let s = row * y_stride;
        if s + w <= y.len() { dst[row * w..row * w + w].copy_from_slice(&y[s..s + w]); }
    }
    for row in 0..h / 2 {
        let s = row * uv_stride;
        let d = y_len + row * w;
        if s + w <= uv.len() {
            for col in (0..w).step_by(2) {
                dst[d + col] = uv[s + col + 1];     // V
                dst[d + col + 1] = uv[s + col];     // U
            }
        }
    }
}

/// Convert packed YUYV (Y0 U Y1 V) to NV21 reusing `dst`.
pub fn yuyv_to_nv21(src: &[u8], stride: usize, w: usize, h: usize, dst: &mut Vec<u8>) {
    let (w, h) = (w & !1, h & !1);
    if w == 0 || h == 0 { dst.clear(); return; }
    nv21_buf(w, h, dst);
    let y_len = w * h;
    for row in 0..h {
        let rs = row * stride;
        let dy = row * w;
        let duv = y_len + (row >> 1) * w;
        for col in (0..w).step_by(2) {
            let i = rs + col * 2;
            if i + 3 >= src.len() { break; }
            dst[dy + col] = src[i];
            dst[dy + col + 1] = src[i + 2];
            if row & 1 == 0 {
                dst[duv + col] = src[i + 3];     // V
                dst[duv + col + 1] = src[i + 1]; // U
            }
        }
    }
}

/// Convert packed UYVY (U Y0 V Y1) to NV21 reusing `dst`.
pub fn uyvy_to_nv21(src: &[u8], stride: usize, w: usize, h: usize, dst: &mut Vec<u8>) {
    let (w, h) = (w & !1, h & !1);
    if w == 0 || h == 0 { dst.clear(); return; }
    nv21_buf(w, h, dst);
    let y_len = w * h;
    for row in 0..h {
        let rs = row * stride;
        let dy = row * w;
        let duv = y_len + (row >> 1) * w;
        for col in (0..w).step_by(2) {
            let i = rs + col * 2;
            if i + 3 >= src.len() { break; }
            dst[dy + col] = src[i + 1];
            dst[dy + col + 1] = src[i + 3];
            if row & 1 == 0 {
                dst[duv + col] = src[i + 2]; // V
                dst[duv + col + 1] = src[i]; // U
            }
        }
    }
}

/// Convert BGRA8888 to NV21 (BT.601 limited range) reusing `dst`.
pub fn bgra_to_nv21(src: &[u8], stride: usize, w: usize, h: usize, dst: &mut Vec<u8>) {
    let (w, h) = (w & !1, h & !1);
    if w == 0 || h == 0 { dst.clear(); return; }
    nv21_buf(w, h, dst);
    let y_len = w * h;
    for row in 0..h {
        let rs = row * stride;
        let dy = row * w;
        let duv = y_len + (row >> 1) * w;
        for col in 0..w {
            let i = rs + col * 4;
            if i + 2 >= src.len() { break; }
            let (b, g, r) = (src[i] as i32, src[i + 1] as i32, src[i + 2] as i32);
            let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            dst[dy + col] = y.clamp(16, 235) as u8;
            if row & 1 == 0 && col & 1 == 0 {
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                dst[duv + col] = v.clamp(16, 240) as u8;
                dst[duv + col + 1] = u.clamp(16, 240) as u8;
            }
        }
    }
}

/// Pick the best resolution from supported candidates, preferring 640x480 then 1280x720.
pub fn choose_size(supported: &[(u32, u32)], req_w: u32, req_h: u32) -> (u32, u32) {
    if supported.is_empty() { return (req_w.max(16) & !1, req_h.max(16) & !1); }
    if supported.contains(&(req_w, req_h)) { return (req_w, req_h); }
    for pref in [(640, 480), (1280, 720)] {
        if supported.contains(&pref) { return pref; }
    }
    *supported.iter().min_by_key(|(w, h)| (*w as i64 - req_w as i64).abs() + (*h as i64 - req_h as i64).abs()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct MockState { opened: bool, started: bool, closed: bool, frames_left: u32, fail_pull: Option<&'static str>, fail_open: Option<&'static str> }
    struct MockBackend(Arc<Mutex<MockState>>);
    impl Backend for MockBackend {
        fn enumerate(&mut self) -> Vec<CamInfo> {
            vec![CamInfo { id: 0, name: "Synthetic Mock".into(), front: true, orientation: 270, sizes: vec![(640, 480), (1280, 720)], max_fps: 30, autofocus: false }]
        }
        fn open(&mut self, _id: u32, w: u32, h: u32, fps: u32) -> Result<(u32, u32, u32), String> {
            let mut s = self.0.lock().unwrap();
            if let Some(e) = s.fail_open { return Err(e.into()); }
            s.opened = true;
            Ok((w, h, fps.min(30)))
        }
        fn start(&mut self, _id: u32) -> Result<(), String> { self.0.lock().unwrap().started = true; Ok(()) }
        fn pull(&mut self, _id: u32, dst: &mut Vec<u8>) -> Result<Option<(u32, u32, i64)>, String> {
            let mut s = self.0.lock().unwrap();
            if let Some(e) = s.fail_pull { return Err(e.into()); }
            if !s.started || s.frames_left == 0 { return Ok(None); }
            s.frames_left -= 1;
            nv21_buf(64, 48, dst);
            dst[..64 * 48].fill(128 + s.frames_left as u8);
            Ok(Some((64, 48, s.frames_left as i64 * 33_000_000)))
        }
        fn stop(&mut self, _id: u32) { self.0.lock().unwrap().started = false; }
        fn close(&mut self, _id: u32) { let mut s = self.0.lock().unwrap(); s.opened = false; s.closed = true; }
    }

    #[test]
    fn disabled_camera_never_opens_or_lists() {
        let st = Arc::new(Mutex::new(MockState { opened: false, started: false, closed: false, frames_left: 2, fail_pull: None, fail_open: None }));
        let mut h = CameraHost::with_backend(false, Box::new(MockBackend(st.clone())));
        assert!(h.cameras().is_empty());
        assert!(h.open(0, 640, 480, 30).is_err());
        assert!(!st.lock().unwrap().opened);
    }

    #[test]
    fn lifecycle_reuses_buffer_and_closes_on_drop() {
        let st = Arc::new(Mutex::new(MockState { opened: false, started: false, closed: false, frames_left: 3, fail_pull: None, fail_open: None }));
        {
            let mut h = CameraHost::with_backend(true, Box::new(MockBackend(st.clone())));
            assert_eq!(h.cameras().len(), 1);
            assert_eq!(h.open(0, 640, 480, 60).unwrap(), (640, 480, 30));
            h.start(0).unwrap();
            let mut buf = Vec::new();
            assert!(h.pull(0, &mut buf).unwrap().is_some());
            let cap = buf.capacity();
            assert!(h.pull(0, &mut buf).unwrap().is_some());
            assert_eq!(buf.capacity(), cap, "frame buffer should be reused without reallocation");
            assert!(h.pull(0, &mut buf).unwrap().is_some());
            assert!(h.pull(0, &mut buf).unwrap().is_none());
        }
        let s = st.lock().unwrap();
        assert!(!s.started);
        assert!(!s.opened);
        assert!(s.closed);
    }

    #[test]
    fn error_states_propagate_cleanly() {
        let st = Arc::new(Mutex::new(MockState { opened: false, started: false, closed: false, frames_left: 1, fail_pull: Some("device disconnected"), fail_open: Some("permission denied") }));
        let mut h = CameraHost::with_backend(true, Box::new(MockBackend(st.clone())));
        assert!(h.open(0, 640, 480, 30).unwrap_err().contains("permission"));
        st.lock().unwrap().fail_open = None;
        h.open(0, 640, 480, 30).unwrap();
        h.start(0).unwrap();
        let mut buf = Vec::new();
        assert!(h.pull(0, &mut buf).unwrap_err().contains("disconnect"));
    }

    #[test]
    fn pixel_converters_produce_valid_nv21_and_reuse_buf() {
        let (w, h) = (8, 8);
        let mut dst = Vec::new();
        let y = vec![100u8; w * h];
        let uv = [90u8, 170u8].repeat(w * h / 4);
        nv12_to_nv21(&y, w, &uv, w, w, h, &mut dst);
        assert_eq!(dst.len(), w * h * 3 / 2);
        assert_eq!((dst[w * h], dst[w * h + 1]), (170, 90));
        let cap = dst.capacity();

        let yuyv = [120u8, 80, 122, 180].repeat(w * h / 2);
        yuyv_to_nv21(&yuyv, w * 2, w, h, &mut dst);
        assert_eq!(dst.capacity(), cap);
        assert_eq!((dst[0], dst[1], dst[w * h], dst[w * h + 1]), (120, 122, 180, 80));

        let uyvy = [70u8, 130, 190, 132].repeat(w * h / 2);
        uyvy_to_nv21(&uyvy, w * 2, w, h, &mut dst);
        assert_eq!(dst.capacity(), cap);
        assert_eq!((dst[0], dst[1], dst[w * h], dst[w * h + 1]), (130, 132, 190, 70));

        let bgra = [255u8, 0, 0, 255].repeat(w * h); // pure blue
        bgra_to_nv21(&bgra, w * 4, w, h, &mut dst);
        assert_eq!(dst.capacity(), cap);
        assert!(dst[w * h + 1] > 200, "blue should have high U");
    }

    #[test]
    fn choose_size_prefers_640x480_then_1280x720() {
        let s = [(320, 240), (1280, 720), (640, 480)];
        assert_eq!(choose_size(&s, 1920, 1080), (640, 480));
        assert_eq!(choose_size(&s, 1280, 720), (1280, 720));
        assert_eq!(choose_size(&[(800, 600), (1280, 720)], 1920, 1080), (1280, 720));
    }
}
