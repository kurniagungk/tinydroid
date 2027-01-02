//! Rust adapter for the macOS AVFoundation bridge (`mac_av.m`).
//! Compatible with both Intel (`x86_64`) and Apple Silicon (`arm64`) Macs.
use super::Backend;
use std::ffi::{c_char, c_void, CStr};
use tinydroid_core::fw::camera::CamInfo;

extern "C" {
    fn td_cam_count() -> i32;
    fn td_cam_info(
        index: i32,
        name_buf: *mut c_char,
        name_cap: i32,
        front: *mut i32,
        orientation: *mut i32,
        sizes_wh: *mut u32,
        sizes_cap: i32,
        max_fps: *mut u32,
        autofocus: *mut i32,
    ) -> i32;
    fn td_cam_open(
        index: i32,
        req_w: u32,
        req_h: u32,
        req_fps: u32,
        out_w: *mut u32,
        out_h: *mut u32,
        out_fps: *mut u32,
        err_buf: *mut c_char,
        err_cap: i32,
    ) -> *mut c_void;
    fn td_cam_start(h: *mut c_void, err_buf: *mut c_char, err_cap: i32) -> i32;
    fn td_cam_pull(
        h: *mut c_void,
        seq: *mut u64,
        dst: *mut u8,
        dst_cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
        out_pts_ns: *mut i64,
        out_len: *mut usize,
        err_buf: *mut c_char,
        err_cap: i32,
    ) -> i32;
    fn td_cam_stop(h: *mut c_void);
    fn td_cam_close(h: *mut c_void);
}

fn cstr_buf(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

pub struct AvBackend {
    handle: *mut c_void,
    open_id: Option<u32>,
    seq: u64,
}
unsafe impl Send for AvBackend {}

impl AvBackend {
    pub fn new() -> AvBackend { AvBackend { handle: std::ptr::null_mut(), open_id: None, seq: 0 } }
}

impl Backend for AvBackend {
    fn enumerate(&mut self) -> Vec<CamInfo> {
        let count = unsafe { td_cam_count() }.max(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let mut name = [0 as c_char; 128];
            let (mut front, mut orientation, mut max_fps, mut af) = (0i32, 0i32, 30u32, 0i32);
            let mut raw_sizes = [0u32; 32];
            let n = unsafe { td_cam_info(i, name.as_mut_ptr(), name.len() as i32, &mut front, &mut orientation, raw_sizes.as_mut_ptr(), 16, &mut max_fps, &mut af) };
            if n < 0 { continue; }
            let mut sizes = Vec::new();
            for k in 0..(n as usize).min(16) {
                let (w, h) = (raw_sizes[k * 2], raw_sizes[k * 2 + 1]);
                if w >= 16 && h >= 16 { sizes.push((w, h)); }
            }
            out.push(CamInfo {
                id: i as u32,
                name: cstr_buf(&name),
                front: front != 0,
                orientation,
                sizes,
                max_fps: max_fps.clamp(1, 30),
                autofocus: af != 0,
            });
        }
        out
    }

    fn open(&mut self, id: u32, w: u32, h: u32, fps: u32) -> Result<(u32, u32, u32), String> {
        if !self.handle.is_null() { self.close(self.open_id.unwrap_or(id)); }
        let (mut ow, mut oh, mut of) = (0u32, 0u32, 0u32);
        let mut err = [0 as c_char; 256];
        let ptr = unsafe { td_cam_open(id as i32, w, h, fps.clamp(1, 30), &mut ow, &mut oh, &mut of, err.as_mut_ptr(), err.len() as i32) };
        if ptr.is_null() {
            let msg = cstr_buf(&err);
            return Err(if msg.is_empty() { "camera unavailable".into() } else { msg });
        }
        self.handle = ptr;
        self.open_id = Some(id);
        self.seq = 0;
        Ok((ow, oh, of.clamp(1, 30)))
    }

    fn start(&mut self, _id: u32) -> Result<(), String> {
        if self.handle.is_null() { return Err("camera not open".into()); }
        let mut err = [0 as c_char; 256];
        let rc = unsafe { td_cam_start(self.handle, err.as_mut_ptr(), err.len() as i32) };
        if rc != 0 { return Err(cstr_buf(&err)); }
        Ok(())
    }

    fn pull(&mut self, _id: u32, dst: &mut Vec<u8>) -> Result<Option<(u32, u32, i64)>, String> {
        if self.handle.is_null() { return Ok(None); }
        let (mut ow, mut oh, mut pts, mut need) = (0u32, 0u32, 0i64, 0usize);
        let mut err = [0 as c_char; 256];
        let rc = unsafe { td_cam_pull(self.handle, &mut self.seq, dst.as_mut_ptr(), dst.capacity(), &mut ow, &mut oh, &mut pts, &mut need, err.as_mut_ptr(), err.len() as i32) };
        if rc == 2 {
            // Buffer was too small for the first frame or resolution change; resize once and retry.
            dst.resize(need, 0);
            let rc2 = unsafe { td_cam_pull(self.handle, &mut self.seq, dst.as_mut_ptr(), dst.capacity(), &mut ow, &mut oh, &mut pts, &mut need, err.as_mut_ptr(), err.len() as i32) };
            if rc2 == 1 { unsafe { dst.set_len(need); } return Ok(Some((ow, oh, pts))); }
            if rc2 < 0 { return Err(cstr_buf(&err)); }
            return Ok(None);
        }
        if rc == 1 {
            unsafe { dst.set_len(need); }
            return Ok(Some((ow, oh, pts)));
        }
        if rc < 0 { return Err(cstr_buf(&err)); }
        Ok(None)
    }

    fn stop(&mut self, _id: u32) {
        if !self.handle.is_null() { unsafe { td_cam_stop(self.handle); } }
    }

    fn close(&mut self, _id: u32) {
        if !self.handle.is_null() {
            unsafe { td_cam_close(self.handle); }
            self.handle = std::ptr::null_mut();
            self.open_id = None;
            self.seq = 0;
        }
    }
}

impl Drop for AvBackend {
    fn drop(&mut self) {
        if let Some(id) = self.open_id { self.close(id); }
    }
}
