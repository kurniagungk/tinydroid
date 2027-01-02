//! Rust adapter for the macOS AVFoundation microphone bridge (`mac_mic.m`).
use super::Backend;
use std::ffi::{c_char, c_void, CStr};

extern "C" {
    fn td_mic_open(
        req_rate: u32,
        req_ch: u32,
        out_rate: *mut u32,
        out_ch: *mut u32,
        err_buf: *mut c_char,
        err_cap: i32,
    ) -> *mut c_void;
    fn td_mic_start(h: *mut c_void, err_buf: *mut c_char, err_cap: i32) -> i32;
    fn td_mic_pull(h: *mut c_void, dst: *mut i16, cap_samples: usize, err_buf: *mut c_char, err_cap: i32) -> isize;
    fn td_mic_stop(h: *mut c_void);
    fn td_mic_close(h: *mut c_void);
}

fn cstr_buf(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

pub struct AvMicBackend {
    handle: *mut c_void,
}
unsafe impl Send for AvMicBackend {}

impl AvMicBackend {
    pub fn new() -> AvMicBackend { AvMicBackend { handle: std::ptr::null_mut() } }
}

impl Backend for AvMicBackend {
    fn open(&mut self, rate: u32, ch: u32) -> Result<(u32, u32), String> {
        if !self.handle.is_null() { self.close(); }
        let (mut orate, mut och) = (0u32, 0u32);
        let mut err = [0 as c_char; 256];
        let ptr = unsafe { td_mic_open(rate, ch.clamp(1, 2), &mut orate, &mut och, err.as_mut_ptr(), err.len() as i32) };
        if ptr.is_null() {
            let msg = cstr_buf(&err);
            return Err(if msg.is_empty() { "microphone unavailable".into() } else { msg });
        }
        self.handle = ptr;
        Ok((orate, och.clamp(1, 2)))
    }

    fn start(&mut self) -> Result<(), String> {
        if self.handle.is_null() { return Err("microphone not open".into()); }
        let mut err = [0 as c_char; 256];
        if unsafe { td_mic_start(self.handle, err.as_mut_ptr(), err.len() as i32) } != 0 {
            return Err(cstr_buf(&err));
        }
        Ok(())
    }

    fn pull(&mut self, dst: &mut Vec<i16>) -> Result<usize, String> {
        if self.handle.is_null() { return Ok(0); }
        if dst.capacity() < 4096 { dst.reserve(4096 - dst.capacity()); }
        let mut err = [0 as c_char; 256];
        let rc = unsafe { td_mic_pull(self.handle, dst.as_mut_ptr(), dst.capacity(), err.as_mut_ptr(), err.len() as i32) };
        if rc < 0 { return Err(cstr_buf(&err)); }
        let n = rc as usize;
        unsafe { dst.set_len(n); }
        Ok(n)
    }

    fn stop(&mut self) {
        if !self.handle.is_null() { unsafe { td_mic_stop(self.handle); } }
    }

    fn close(&mut self) {
        if !self.handle.is_null() {
            unsafe { td_mic_close(self.handle); }
            self.handle = std::ptr::null_mut();
        }
    }
}

impl Drop for AvMicBackend {
    fn drop(&mut self) { self.close(); }
}
