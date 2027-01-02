// Some texts follow Android (Apache-2.0), see NOTICE
//! Android `android.media.AudioRecord` backed by the host trait.
//! Disabled unless `tinydroid.mic=true` and the app holds `android.permission.RECORD_AUDIO`.
use super::os::{wake_looper, Cb};
use crate::natives::lang::err;
use crate::vm::*;
use std::collections::VecDeque;

const SUCCESS: i64 = 0;
const ERROR: i64 = -1;
const ERROR_BAD_VALUE: i64 = -2;
const ERROR_INVALID_OPERATION: i64 = -3;
const ERROR_DEAD_OBJECT: i64 = -6;
const ERROR_SETUP_NATIVEINITFAILED: i64 = -20;

const NATIVE_EVENT_MARKER: i32 = 2;
const NATIVE_EVENT_NEW_POS: i32 = 3;

const MAX_QUEUE_SAMPLES: usize = 48_000 * 2 * 4;

struct Session {
    rate: u32,
    ch: u32,
    fmt: u32,
    cap_frames: usize,
    recording: bool,
    silent: bool,
    peer: u32,
    looper: u32,
    marker: u32,
    period: u32,
    pos: u64,
    next_fill_ns: u64,
    queue: VecDeque<i16>,
    scratch: Vec<i16>,
}

#[derive(Default)]
pub struct State {
    active: Option<Session>,
    next_session: u32,
}

/// Microphone capture is opt-in and off by default.
pub fn enabled(vm: &Vm) -> bool {
    vm.props.iter().any(|(k, v)| k == "tinydroid.mic" && v == "true")
}

pub(super) fn busy(vm: &Vm) -> bool { vm.ext.fw.mic.active.is_some() }

/// Respect Android runtime `RECORD_AUDIO` permission stored in `/data/system/grants/<pkg>`.
pub(super) fn has_perm(vm: &mut Vm) -> bool {
    let pkg = vm.ext.fw.pkg.clone();
    if pkg.is_empty() { return false; }
    if pkg == "android" { return true; }
    let path = format!("/data/system/grants/{pkg}");
    vm.ext.files.slurp(&path).is_some_and(|b| String::from_utf8_lossy(&b).lines().any(|l| l.trim() == "android.permission.RECORD_AUDIO"))
}

fn sample_bytes(fmt: u32) -> usize {
    match fmt { 3 => 1, 4 => 4, _ => 2 }
}

fn post_event(vm: &mut Vm, peer: u32, looper: u32, what: i32) {
    if peer == 0 || looper == 0 || looper as usize >= vm.ext.fw.loopers.len() { return; }
    let g = vm.globals[peer as usize];
    if g == 0 { return; }
    let g2 = vm.global(g);
    vm.ext.fw.loopers[looper as usize].cbs.push_back(Cb::Call(
        g2,
        "Landroid/media/AudioRecord;",
        "postEventFromNative(Ljava/lang/Object;IIILjava/lang/Object;)V",
        vec![what as u32, 0, 0, 0],
    ));
    wake_looper(vm, looper);
}

/// Convert interleaved 16-bit PCM samples into Android `AudioRecord` target bytes.
pub fn encode_pcm(samples: &[i16], fmt: u32, dst: &mut [u8]) -> usize {
    match fmt {
        3 => {
            let n = samples.len().min(dst.len());
            for i in 0..n { dst[i] = ((samples[i] >> 8) + 128).clamp(0, 255) as u8; }
            n
        }
        4 => {
            let n = samples.len().min(dst.len() / 4);
            for i in 0..n {
                let f = (samples[i] as f32 / 32768.0).clamp(-1.0, 1.0);
                dst[i * 4..i * 4 + 4].copy_from_slice(&f.to_le_bytes());
            }
            n * 4
        }
        _ => {
            let n = samples.len().min(dst.len() / 2);
            for i in 0..n {
                dst[i * 2..i * 2 + 2].copy_from_slice(&samples[i].to_le_bytes());
            }
            n * 2
        }
    }
}

/// AudioRecord writes from the direct buffer's base, ignoring position and limit.
fn direct_read(ad: u64, requested: usize, capacity: usize) -> (*mut u8, usize) {
    (ad as usize as *mut u8, requested.min(capacity))
}

fn finish_read(vm: &mut Vm, val: i64) -> Result<i64, Trap> {
    let th = vm.t();
    th.nstate = 0;
    th.saved = 0;
    th.wake_at = u64::MAX;
    Ok(val)
}

/// Stop and release any active microphone session immediately.
pub fn stop_all(vm: &mut Vm) {
    if super::recorder::using_mic(vm) { super::recorder::end(vm, false); }
    let Some(s) = vm.ext.fw.mic.active.take() else { return };
    if !s.silent {
        if s.recording { vm.host.mic_stop(); }
        vm.host.mic_close();
    }
    if s.peer != 0 { vm.drop_global(s.peer); }
}

fn pull_into_queue(vm: &mut Vm) -> Result<(), String> {
    let silent = vm.ext.fw.mic.active.as_ref().is_some_and(|s| s.silent);
    if silent {
        let now = vm.host.now();
        let Some(s) = vm.ext.fw.mic.active.as_mut() else { return Ok(()) };
        if !s.recording { return Ok(()); }
        if s.next_fill_ns == 0 || now < s.next_fill_ns { return Ok(()); }
        let elapsed_ns = (now - s.next_fill_ns).min(200_000_000);
        let frames = (elapsed_ns as u128 * s.rate as u128 / 1_000_000_000) as usize;
        if frames > 0 {
            let step_ns = (frames as u128 * 1_000_000_000 / s.rate as u128) as u64;
            s.next_fill_ns = s.next_fill_ns.saturating_add(step_ns);
            let n = frames * s.ch as usize;
            for _ in 0..n {
                if s.queue.len() >= MAX_QUEUE_SAMPLES { s.queue.pop_front(); }
                s.queue.push_back(0);
            }
        }
        return Ok(());
    }
    let Some(s) = vm.ext.fw.mic.active.as_mut() else { return Ok(()) };
    if !s.recording { return Ok(()); }
    let mut tmp = std::mem::take(&mut s.scratch);
    tmp.clear();
    let res = vm.host.mic_pull(&mut tmp);
    if let Some(s) = vm.ext.fw.mic.active.as_mut() {
        if let Ok(n) = res {
            let take = n.min(tmp.len());
            for &v in &tmp[..take] {
                if s.queue.len() >= MAX_QUEUE_SAMPLES { s.queue.pop_front(); }
                s.queue.push_back(v);
            }
        }
        s.scratch = tmp;
    }
    res.map(|_| ())
}

fn read_bytes(vm: &mut Vm, a: A, dst_ptr: &dyn Fn(&Vm) -> *mut u8, max_bytes: usize, block: bool) -> Result<i64, Trap> {
    let h = vm.get_field(a.r(0), "mNativeRecorderInJavaObj");
    let Some(silent) = vm.ext.fw.mic.active.as_ref().map(|s| s.silent) else {
        return finish_read(vm, ERROR_INVALID_OPERATION);
    };
    if h == 0 { return finish_read(vm, ERROR_INVALID_OPERATION); }
    if !silent && (!enabled(vm) || !has_perm(vm)) {
        stop_all(vm);
        return finish_read(vm, ERROR_DEAD_OBJECT);
    }
    if let Err(msg) = pull_into_queue(vm) {
        vm.log(5, "mic", &format!("capture error: {msg}"));
        stop_all(vm);
        return finish_read(vm, ERROR_DEAD_OBJECT);
    }
    let done_bytes = {
        let th = vm.t();
        if th.nstate == 0 { th.nstate = 1; th.saved = 0; 0 } else { th.saved as usize }
    };
    let (chunk, fmt, ch, want_bytes, recording, rate, events) = {
        let Some(s) = vm.ext.fw.mic.active.as_mut() else { return finish_read(vm, ERROR_INVALID_OPERATION) };
        let sb = sample_bytes(s.fmt);
        let ch = s.ch as usize;
        let frame_bytes = sb * ch;
        let want_bytes = (max_bytes / frame_bytes) * frame_bytes;
        if want_bytes == 0 { return finish_read(vm, 0); }

        let rem_samples = want_bytes.saturating_sub(done_bytes) / sb;
        let avail_frames = s.queue.len() / ch;
        let take_frames = avail_frames.min(rem_samples / ch);
        let take_samples = take_frames * ch;

        let mut chunk = Vec::with_capacity(take_samples);
        let mut events = Vec::new();
        if take_samples > 0 {
            for _ in 0..take_samples {
                if let Some(v) = s.queue.pop_front() { chunk.push(v); }
            }
            let p0 = s.pos;
            s.pos += take_frames as u64;
            let p1 = s.pos;
            if s.marker != 0 && p0 < s.marker as u64 && p1 >= s.marker as u64 { events.push((s.peer, s.looper, NATIVE_EVENT_MARKER)); }
            if s.period != 0 && p0 / s.period as u64 != p1 / s.period as u64 { events.push((s.peer, s.looper, NATIVE_EVENT_NEW_POS)); }
        }
        (chunk, s.fmt, ch, want_bytes, s.recording, s.rate.max(8000), events)
    };
    let sb = sample_bytes(fmt);
    let written = if !chunk.is_empty() {
        let ptr = dst_ptr(vm);
        let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(done_bytes), chunk.len() * sb) };
        encode_pcm(&chunk, fmt, dst)
    } else { 0 };
    for (peer, looper, what) in events { post_event(vm, peer, looper, what); }

    let total_done = done_bytes + written;
    if total_done >= want_bytes || !block || !recording {
        return finish_read(vm, total_done as i64);
    }
    let rem_frames = want_bytes.saturating_sub(total_done) / (sb * ch);
    let th = vm.t();
    th.saved = total_done as u32;
    // Wait roughly 10 ms for more microphone samples without blocking the emulator thread.
    let wait_ns = (10_000_000u64).min((rem_frames as u64).max(1) * 1_000_000_000 / rate as u64).max(2_000_000);
    th.wake_at = vm.host.now() + wait_ns;
    Err(Trap::Block(Wait::Sleep))
}

/// Non-blocking poll called from `Machine::step_`. Keeps ring buffer fresh only while recording.
pub fn tick(vm: &mut Vm) -> u64 {
    if super::recorder::using_mic(vm) && !super::recorder::using_video(vm) {
        super::recorder::tick(vm);
        return 20_000_000;
    }
    let Some(s) = vm.ext.fw.mic.active.as_ref() else { return u64::MAX };
    if !s.recording || s.silent { return u64::MAX; }
    if !enabled(vm) || !has_perm(vm) {
        stop_all(vm);
        return u64::MAX;
    }
    if let Err(msg) = pull_into_queue(vm) {
        vm.log(5, "mic", &format!("capture error: {msg}"));
        stop_all(vm);
        return u64::MAX;
    }
    20_000_000
}

pub fn register(n: &mut Nats) {
    n.class("Landroid/media/AudioRecord;");
    n.n("native_get_min_buff_size", |_, a| {
        let (rate, ch, fmt) = (a.i(0), a.i(1), a.u(2));
        let b = match fmt { 3 => 1, 2 => 2, 4 => 4, _ => return Ok(ERROR_BAD_VALUE as u32 as u64) };
        if !(4000..=192_000).contains(&rate) || !(1..=2).contains(&ch) { return Ok(ERROR_BAD_VALUE as u32 as u64); }
        Ok(((rate / 25).max(256) * ch * b) as u64)
    });
    n.n("native_setup", |vm, a| {
        if busy(vm) || super::recorder::using_mic(vm) {
            return Ok(ERROR_SETUP_NATIVEINITFAILED as u32 as u64);
        }
        // Instance signature: (Object thisRef, Object attrs, int[] sampleRate, int channelMask,
        // int channelIndexMask, int audioFormat, int buffSizeInBytes, int[] sessionId,
        // String opPackageName, long nativeRecordInJavaObj).
        let rate_arr = a.r(3);
        if rate_arr == 0 || vm.heap.len(rate_arr) == 0 { return Ok(ERROR_BAD_VALUE as u32 as u64); }
        let req_rate = vm.heap.r32(rate_arr, 8).clamp(8000, 96_000);
        let ch = if a.u(5) != 0 { a.u(5).count_ones() } else { a.u(4).count_ones() }.clamp(1, 2);
        let fmt = match a.u(6) { 0 | 1 => 2, f => f };
        if !matches!(fmt, 2 | 3 | 4) { return Ok(ERROR_BAD_VALUE as u32 as u64); }
        let silent = !enabled(vm) || !has_perm(vm);
        let (rate, got_ch) = if silent {
            // CameraX opens AudioRecord even when muted/no-mic; supply paced silence without touching the host mic.
            (req_rate, ch)
        } else {
            match vm.host.mic_open(req_rate, ch) {
                Ok(v) => v,
                Err(e) => {
                    vm.log(5, "mic", &format!("open failed: {e}"));
                    return Ok(ERROR_SETUP_NATIVEINITFAILED as u32 as u64);
                }
            }
        };
        vm.heap.w32(rate_arr, 8, rate);
        let sid_arr = a.r(8);
        if sid_arr != 0 && vm.heap.len(sid_arr) > 0 && vm.heap.r32(sid_arr, 8) == 0 {
            vm.ext.fw.mic.next_session += 8;
            let sid = vm.ext.fw.mic.next_session;
            vm.heap.w32(sid_arr, 8, sid);
        }
        let peer = vm.global(a.r(1));
        let looper = { let l = super::os::looper_of(vm); if l != 0 { l } else { vm.ext.fw.main_looper } };
        let cap_frames = (a.u(7) as usize / (sample_bytes(fmt) * got_ch.max(1) as usize)).max(rate as usize / 25);
        vm.ext.fw.mic.active = Some(Session {
            rate, ch: got_ch.clamp(1, 2), fmt, cap_frames, recording: false, silent,
            peer, looper, marker: 0, period: 0, pos: 0, next_fill_ns: 0, queue: VecDeque::new(), scratch: Vec::with_capacity(4096),
        });
        vm.set_field(a.r(0), "mNativeRecorderInJavaObj", 1);
        Ok(SUCCESS as u64)
    });
    n.n("native_start", |vm, a| {
        if vm.get_field(a.r(0), "mNativeRecorderInJavaObj") == 0 { return Ok(ERROR_INVALID_OPERATION as u32 as u64); }
        let Some(silent) = vm.ext.fw.mic.active.as_ref().map(|s| s.silent) else { return Ok(ERROR_INVALID_OPERATION as u32 as u64) };
        if vm.ext.fw.mic.active.as_ref().is_some_and(|s| s.recording) { return Ok(SUCCESS as u64); }
        if !silent {
            if !enabled(vm) || !has_perm(vm) { stop_all(vm); return Ok(ERROR as u32 as u64); }
            if let Err(e) = vm.host.mic_start() {
                vm.log(5, "mic", &format!("start failed: {e}"));
                return Ok(ERROR as u32 as u64);
            }
        }
        let now = vm.host.now();
        if let Some(s) = vm.ext.fw.mic.active.as_mut() {
            s.recording = true;
            s.pos = 0;
            s.next_fill_ns = now;
            s.queue.clear();
        }
        Ok(SUCCESS as u64)
    });
    n.n("native_stop", |vm, _| {
        if let Some(s) = vm.ext.fw.mic.active.as_mut() {
            if s.recording {
                s.recording = false;
                s.next_fill_ns = 0;
                s.queue.clear();
                if !s.silent { vm.host.mic_stop(); }
            }
        }
        Ok(0)
    });
    fn free(vm: &mut Vm, a: A) -> NRes {
        if vm.get_field(a.r(0), "mNativeRecorderInJavaObj") != 0 {
            vm.set_field(a.r(0), "mNativeRecorderInJavaObj", 0);
            stop_all(vm);
        }
        Ok(0)
    }
    n.n("native_release", free);
    n.n("native_finalize", free);
    n.n("native_read_in_byte_array", |vm, a| {
        let r = a.r(1);
        let o = a.u(2) as usize;
        read_bytes(vm, a, &move |vm| unsafe { vm.heap.ptr(r).add(8 + o) }, a.u(3) as usize, a.z(4)).map(|n| n as u32 as u64)
    });
    n.n("native_read_in_short_array", |vm, a| {
        let r = a.r(1);
        let o = a.u(2) as usize;
        read_bytes(vm, a, &move |vm| unsafe { vm.heap.ptr(r).add(8 + o * 2) }, a.u(3) as usize * 2, a.z(4)).map(|n| if n < 0 { n as u32 as u64 } else { (n / 2) as u64 })
    });
    n.n("native_read_in_float_array", |vm, a| {
        let r = a.r(1);
        let o = a.u(2) as usize;
        read_bytes(vm, a, &move |vm| unsafe { vm.heap.ptr(r).add(8 + o * 4) }, a.u(3) as usize * 4, a.z(4)).map(|n| if n < 0 { n as u32 as u64 } else { (n / 4) as u64 })
    });
    n.n("native_read_in_direct_buffer", |vm, a| {
        let r = a.r(1);
        let ad = vm.get_field(r, "address");
        if ad == 0 { return err("Ljava/lang/IllegalArgumentException;", "ByteBuffer is not direct"); }
        let cap = (vm.get_field(r, "capacity") as i32).max(0) as usize;
        let (dst, len) = direct_read(ad, a.u(2) as usize, cap);
        read_bytes(vm, a, &move |_| dst, len, a.z(3)).map(|n| n as u32 as u64)
    });
    n.n("native_get_buffer_size_in_frames", |vm, _| Ok(vm.ext.fw.mic.active.as_ref().map_or(ERROR_INVALID_OPERATION, |s| s.cap_frames as i64) as u32 as u64));
    n.n("native_set_marker_pos", |vm, a| Ok(vm.ext.fw.mic.active.as_mut().map_or(ERROR_INVALID_OPERATION, |s| { s.marker = a.u(1); SUCCESS }) as u32 as u64));
    n.n("native_get_marker_pos", |vm, _| Ok(vm.ext.fw.mic.active.as_ref().map_or(0, |s| s.marker as u64)));
    n.n("native_set_pos_update_period", |vm, a| Ok(vm.ext.fw.mic.active.as_mut().map_or(ERROR_INVALID_OPERATION, |s| { s.period = a.u(1); SUCCESS }) as u32 as u64));
    n.n("native_get_pos_update_period", |vm, _| Ok(vm.ext.fw.mic.active.as_ref().map_or(0, |s| s.period as u64)));
    n.n("native_get_timestamp", |vm, a| {
        if a.r(1) == 0 { return Ok(ERROR_BAD_VALUE as u32 as u64); }
        let Some(s) = vm.ext.fw.mic.active.as_ref() else { return Ok(ERROR_INVALID_OPERATION as u32 as u64) };
        if s.pos == 0 || !s.recording { return Ok(ERROR_INVALID_OPERATION as u32 as u64); }
        let now = vm.host.now();
        vm.set_field(a.r(1), "framePosition", s.pos);
        vm.set_field(a.r(1), "nanoTime", now);
        Ok(0)
    });
    n.n("native_getPortId", |_, _| Ok(2));
    n.n("native_getRoutedDeviceId", |_, _| Ok(0));
    n.n("native_setInputDevice", |_, _| Ok(1));
    n.n("native_get_active_microphones", |_, _| Ok(ERROR_INVALID_OPERATION as u32 as u64));
    for s in ["native_enableDeviceCallback", "native_disableDeviceCallback", "native_set_preferred_microphone_direction", "native_set_preferred_microphone_field_dimension"] {
        n.n(s, |_, _| Ok(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_pcm_formats() {
        let samples = [0i16, i16::MAX, i16::MIN, 16384];
        let mut b16 = [0u8; 8];
        assert_eq!(encode_pcm(&samples, 2, &mut b16), 8);
        assert_eq!(i16::from_le_bytes([b16[2], b16[3]]), i16::MAX);

        let mut b8 = [0u8; 4];
        assert_eq!(encode_pcm(&samples, 3, &mut b8), 4);
        assert_eq!(b8[0], 128);
        assert_eq!(b8[1], 255);
        assert_eq!(b8[2], 0);

        let mut bf = [0u8; 16];
        assert_eq!(encode_pcm(&samples, 4, &mut bf), 16);
        let f1 = f32::from_le_bytes([bf[4], bf[5], bf[6], bf[7]]);
        assert!(f1 > 0.99 && f1 <= 1.0);
    }

    #[test]
    fn direct_read_starts_at_base_and_respects_capacity() {
        let mut buf = [0u8; 2048];
        let base = buf.as_mut_ptr();
        // CameraX requests 7680 bytes with a 2048-byte direct buffer.
        assert_eq!(direct_read(base as u64, 7680, buf.len()), (base, 2048));
        assert_eq!(direct_read(base as u64, 256, buf.len()), (base, 256));
        assert_eq!(direct_read(base as u64, 256, 0), (base, 0));
    }

    #[test]
    fn finish_read_resets_continuation_state() {
        struct DummyHost(u64);
        impl Host for DummyHost {
            fn now(&self) -> u64 { self.0 }
            fn wall_ms(&self) -> i64 { 0 }
            fn log(&mut self, _: i32, _: &str, _: &str) {}
            fn random(&mut self, b: &mut [u8]) { b.fill(0); }
        }
        let mut vm = Vm::new(Box::new(DummyHost(1_000_000)));
        let tid = vm.new_thread("mic-test");
        vm.cur = vm.thread(tid);
        vm.t().nstate = 1;
        vm.t().saved = 1024;
        vm.t().wake_at = 123_456;
        assert!(matches!(finish_read(&mut vm, 2048), Ok(2048)));
        let th = vm.t();
        assert_eq!(th.nstate, 0);
        assert_eq!(th.saved, 0);
        assert_eq!(th.wake_at, u64::MAX);
    }

    #[test]
    fn silent_session_produces_paced_zero_pcm_without_host_mic() {
        struct NoMicHost(u64);
        impl Host for NoMicHost {
            fn now(&self) -> u64 { self.0 }
            fn wall_ms(&self) -> i64 { 0 }
            fn log(&mut self, _: i32, _: &str, _: &str) {}
            fn random(&mut self, b: &mut [u8]) { b.fill(0); }
            fn mic_open(&mut self, _: u32, _: u32) -> Result<(u32, u32), String> { panic!("host mic_open called"); }
            fn mic_start(&mut self) -> Result<(), String> { panic!("host mic_start called"); }
            fn mic_pull(&mut self, _: &mut Vec<i16>) -> Result<usize, String> { panic!("host mic_pull called"); }
            fn mic_stop(&mut self) { panic!("host mic_stop called"); }
            fn mic_close(&mut self) { panic!("host mic_close called"); }
        }
        let mut vm = Vm::new(Box::new(NoMicHost(100_000_000)));
        let tid = vm.new_thread("mic-silent-test");
        vm.cur = vm.thread(tid);
        vm.ext.fw.mic.active = Some(Session {
            rate: 48_000, ch: 1, fmt: 2, cap_frames: 1920,
            recording: true, silent: true, peer: 0, looper: 0,
            marker: 0, period: 0, pos: 0, next_fill_ns: 100_000_000,
            queue: VecDeque::new(), scratch: Vec::new(),
        });
        // No time elapsed yet -> no samples generated.
        assert!(pull_into_queue(&mut vm).is_ok());
        assert_eq!(vm.ext.fw.mic.active.as_ref().unwrap().queue.len(), 0);
        // Advance 25 ms -> 1200 zero samples at 48 kHz mono.
        vm.host = Box::new(NoMicHost(125_000_000));
        assert!(pull_into_queue(&mut vm).is_ok());
        let q = &vm.ext.fw.mic.active.as_ref().unwrap().queue;
        assert_eq!(q.len(), 1200);
        assert!(q.iter().all(|&s| s == 0));
        // Stopping and dropping silent session must not call host mic_stop/mic_close.
        stop_all(&mut vm);
        assert!(vm.ext.fw.mic.active.is_none());
    }
}
