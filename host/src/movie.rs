use std::ffi::{c_char, c_void, CString};
use std::path::PathBuf;
use tinydroid_core::{vfs::MovieTarget, vm::{AudioWrite, AudioEncConfig, AudioEncoder, EncodedPacket, Movie, MovieConfig, VideoEncConfig, VideoEncoder}};

extern "C" {
    fn td_movie_open(path: *const c_char, w: u32, h: u32, fps: u32, rotation: u32, bitrate: u32, rate: u32, ch: u32, audio_rate: u32) -> *mut c_void;
    fn td_movie_video(ctx: *mut c_void, buf: *const u8, w: usize, h: usize, ns: i64) -> i32;
    fn td_movie_audio(ctx: *mut c_void, pcm: *const i16, count: usize, ns: i64) -> i32;
    fn td_movie_close(ctx: *mut c_void, finish: i32) -> i32;

    fn td_venc_open(w: i32, h: i32, fps: i32, bitrate: i32, key_interval: i32) -> *mut c_void;
    fn td_venc_frame(ctx: *mut c_void, y: *const u8, ys: usize, u: *const u8, us: usize, v: *const u8, vs: usize, pts_ns: i64) -> i32;
    fn td_venc_flush(ctx: *mut c_void);
    fn td_venc_csd(ctx: *mut c_void, index: i32, out: *mut u8, cap: usize, need: *mut usize) -> i32;
    fn td_venc_pop(ctx: *mut c_void, out: *mut u8, cap: usize, need: *mut usize, pts_us: *mut i64, key: *mut i32) -> i32;
    fn td_venc_close(ctx: *mut c_void);

    fn td_aenc_open(rate: i32, channels: i32, bitrate: i32) -> *mut c_void;
    fn td_aenc_pcm(ctx: *mut c_void, pcm: *const i16, samples: usize, pts_us: i64) -> i32;
    fn td_aenc_flush(ctx: *mut c_void);
    fn td_aenc_csd(ctx: *mut c_void, out: *mut u8, cap: usize, need: *mut usize) -> i32;
    fn td_aenc_pop(ctx: *mut c_void, out: *mut u8, cap: usize, need: *mut usize, pts_us: *mut i64) -> i32;
    fn td_aenc_close(ctx: *mut c_void);
}

struct Aenc { ctx: *mut c_void }
unsafe impl Send for Aenc {}

pub fn audio_encoder(c: &AudioEncConfig) -> Option<Box<dyn AudioEncoder>> {
    if !matches!(c.rate, 16000 | 32000 | 44100 | 48000) || !matches!(c.channels, 1 | 2) { return None; }
    let ctx = unsafe { td_aenc_open(c.rate as i32, c.channels as i32, c.bitrate as i32) };
    if ctx.is_null() { None } else { Some(Box::new(Aenc { ctx })) }
}

impl AudioEncoder for Aenc {
    fn encode_pcm(&mut self, pcm: &[i16], pts_us: i64) -> bool {
        !self.ctx.is_null() && unsafe { td_aenc_pcm(self.ctx, pcm.as_ptr(), pcm.len(), pts_us) != 0 }
    }
    fn flush(&mut self) {
        if !self.ctx.is_null() { unsafe { td_aenc_flush(self.ctx); } }
    }
    fn csd0(&self) -> Option<Vec<u8>> {
        if self.ctx.is_null() { return None; }
        let mut need = 0usize;
        if unsafe { td_aenc_csd(self.ctx, std::ptr::null_mut(), 0, &mut need) } != 2 || need == 0 { return None; }
        let mut buf = vec![0u8; need];
        if unsafe { td_aenc_csd(self.ctx, buf.as_mut_ptr(), buf.len(), &mut need) } == 1 { buf.truncate(need); Some(buf) } else { None }
    }
    fn pop(&mut self) -> Option<EncodedPacket> {
        if self.ctx.is_null() { return None; }
        let (mut need, mut pts_us) = (0usize, 0i64);
        if unsafe { td_aenc_pop(self.ctx, std::ptr::null_mut(), 0, &mut need, &mut pts_us) } != 2 || need == 0 { return None; }
        let mut data = vec![0u8; need];
        if unsafe { td_aenc_pop(self.ctx, data.as_mut_ptr(), data.len(), &mut need, &mut pts_us) } == 1 {
            data.truncate(need);
            Some(EncodedPacket { data, pts_us, key: true })
        } else { None }
    }
}

impl Drop for Aenc {
    fn drop(&mut self) {
        if !self.ctx.is_null() { unsafe { td_aenc_close(self.ctx); } self.ctx = std::ptr::null_mut(); }
    }
}

struct Venc { ctx: *mut c_void }
unsafe impl Send for Venc {}

pub fn video_encoder(c: &VideoEncConfig) -> Option<Box<dyn VideoEncoder>> {
    if !matches!((c.w, c.h), (640, 480) | (1280, 720)) && (c.w < 16 || c.h < 16 || c.w > 1920 || c.h > 1920 || (c.w | c.h) & 1 != 0) {
        return None;
    }
    let ctx = unsafe { td_venc_open(c.w as i32, c.h as i32, c.fps.clamp(1, 60) as i32, c.bitrate as i32, c.key_interval as i32) };
    if ctx.is_null() { None } else { Some(Box::new(Venc { ctx })) }
}

impl VideoEncoder for Venc {
    fn encode_i420(&mut self, y: &[u8], ys: usize, u: &[u8], us: usize, v: &[u8], vs: usize, pts_ns: i64) -> bool {
        !self.ctx.is_null() && unsafe { td_venc_frame(self.ctx, y.as_ptr(), ys, u.as_ptr(), us, v.as_ptr(), vs, pts_ns) != 0 }
    }
    fn flush(&mut self) {
        if !self.ctx.is_null() { unsafe { td_venc_flush(self.ctx); } }
    }
    fn csd(&self, index: usize) -> Option<Vec<u8>> {
        if self.ctx.is_null() { return None; }
        let mut need = 0usize;
        let rc = unsafe { td_venc_csd(self.ctx, index as i32, std::ptr::null_mut(), 0, &mut need) };
        if rc != 2 || need == 0 { return None; }
        let mut buf = vec![0u8; need];
        let rc2 = unsafe { td_venc_csd(self.ctx, index as i32, buf.as_mut_ptr(), buf.len(), &mut need) };
        if rc2 == 1 { buf.truncate(need); Some(buf) } else { None }
    }
    fn pop(&mut self) -> Option<EncodedPacket> {
        if self.ctx.is_null() { return None; }
        let (mut need, mut pts_us, mut key) = (0usize, 0i64, 0i32);
        let rc = unsafe { td_venc_pop(self.ctx, std::ptr::null_mut(), 0, &mut need, &mut pts_us, &mut key) };
        if rc != 2 || need == 0 { return None; }
        let mut data = vec![0u8; need];
        let rc2 = unsafe { td_venc_pop(self.ctx, data.as_mut_ptr(), data.len(), &mut need, &mut pts_us, &mut key) };
        if rc2 == 1 { data.truncate(need); Some(EncodedPacket { data, pts_us, key: key != 0 }) } else { None }
    }
}

impl Drop for Venc {
    fn drop(&mut self) {
        if !self.ctx.is_null() { unsafe { td_venc_close(self.ctx); } self.ctx = std::ptr::null_mut(); }
    }
}

struct Writer {
    ctx: *mut c_void, path: PathBuf, out: Option<MovieTarget>, size: (u32, u32), ch: usize, limit: u64,
}

pub fn open(out: MovieTarget, c: &MovieConfig) -> Option<Box<dyn Movie>> {
    use std::os::unix::fs::DirBuilderExt;
    let audio_only = (c.w, c.h, c.fps) == (0, 0, 0);
    if audio_only {
        if c.rate == 0 { return None; }
    } else if !matches!((c.w, c.h), (640, 480) | (1280, 720)) || !(1..=30).contains(&c.fps) { return None; }
    if !matches!((c.rate, c.channels), (0, 0) | (44100 | 48000, 1 | 2)) { return None; }
    let mut dir = std::env::temp_dir();
    dir.push(format!("td-movie-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos()));
    let path = dir.join(if audio_only { "audio.m4a" } else { "movie.mp4" });
    let name = CString::new(path.to_str()?).ok()?;
    std::fs::DirBuilder::new().mode(0o700).create(dir).ok()?;
    let ctx = unsafe { td_movie_open(name.as_ptr(), c.w, c.h, c.fps, c.rotation, c.bitrate, c.rate, c.channels, c.audio_bitrate) };
    let writer = Writer { ctx, path, out: Some(out), size: (c.w, c.h), ch: c.channels as usize, limit: c.limit };
    if ctx.is_null() { None } else { Some(Box::new(writer)) }
}

impl Movie for Writer {
    fn near_limit(&self) -> bool {
        self.path.metadata().is_ok_and(|m| m.len().saturating_add(65536) >= self.limit)
    }
    fn write_video_nv21(&mut self, buf: &[u8], w: u32, h: u32, ns: u64) -> bool {
        w != 0 && (w, h) == self.size && buf.len() >= (w*h*3/2) as usize &&
            unsafe { td_movie_video(self.ctx, buf.as_ptr(), w as usize, h as usize, ns as i64) != 0 }
    }
    fn write_audio_pcm(&mut self, samples: &[i16], ns: u64) -> AudioWrite {
        if self.ch == 0 || samples.is_empty() || samples.len() % self.ch != 0 { return AudioWrite::Failed; }
        match unsafe { td_movie_audio(self.ctx, samples.as_ptr(), samples.len(), ns as i64) } {
            1 => AudioWrite::Written,
            -1 => AudioWrite::Busy,
            _ => AudioWrite::Failed,
        }
    }
    fn finish(mut self: Box<Self>) -> bool {
        let ctx = std::mem::replace(&mut self.ctx, std::ptr::null_mut());
        (unsafe { td_movie_close(ctx, 1) != 0 }) &&
            (self.limit == 0 || self.path.metadata().is_ok_and(|m| m.len() <= self.limit)) &&
            std::fs::File::open(&self.path).is_ok_and(|mut f| self.out.take().unwrap()(&mut f))
    }
    fn abort(self: Box<Self>) { drop(self); }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.ctx.is_null() { unsafe { td_movie_close(self.ctx, 0); } }
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(self.path.parent().unwrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn synthetic_m4a() {
        for (rate, channels) in [(44100, 2), (48000, 1)] {
            let c = MovieConfig { w: 0, h: 0, fps: 0, rotation: 0, bitrate: 0, rate, channels, audio_bitrate: 128000, limit: 0 };
            let bytes = Rc::new(RefCell::new(Vec::new()));
            let result = bytes.clone();
            let mut writer = open(Box::new(move |f| f.read_to_end(&mut result.borrow_mut()).is_ok()), &c).unwrap();
            let pcm: Vec<_> = (0..rate*channels/50).map(|i| (8000.0 * ((i/channels) as f64 * std::f64::consts::TAU * 440.0 / rate as f64).sin()) as i16).collect();
            for i in 0..50 {
                assert_eq!(writer.write_audio_pcm(&pcm, i * 20_000_000), AudioWrite::Written);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(writer.finish());
            let bytes = bytes.borrow();
            let atom = |name| bytes.windows(4).any(|p| p == name);
            assert!(atom(b"ftyp") && atom(b"moov") && atom(b"mdat") && atom(b"mp4a") && !atom(b"avc1"));
            let mut aborted = open(Box::new(|_| panic!("published aborted audio")), &c).unwrap();
            assert_eq!(aborted.write_audio_pcm(&pcm, 0), AudioWrite::Written);
            aborted.abort();
        }
    }

    #[test]
    fn synthetic_mp4() {
        for (w, h, rate, channels) in [(640, 480, 0, 0), (1280, 720, 48000, 1)] {
            let c = MovieConfig { w, h, fps: 30, rotation: 90, bitrate: 3000000, rate, channels, audio_bitrate: 96000, limit: 0 };
            let bytes = Rc::new(RefCell::new(Vec::new()));
            let result = bytes.clone();
            let mut movie = open(Box::new(move |f| f.read_to_end(&mut result.borrow_mut()).is_ok()), &c).unwrap();
            let mut frame = vec![128; (w*h*3/2) as usize];
            for i in 0..30 {
                let pts = i * 1_000_000_000 / 30;
                frame[..(w*h) as usize].fill(30 + i as u8 * 6);
                assert!(movie.write_video_nv21(&frame, w, h, pts));
                if rate > 0 {
                    let samples: Vec<_> = (0..1600).map(|j| (8000.0 * ((i*1600+j) as f64 * std::f64::consts::TAU * 440.0 / 48000.0).sin()) as i16).collect();
                    assert_eq!(movie.write_audio_pcm(&samples, pts), AudioWrite::Written);
                }
                std::thread::sleep(std::time::Duration::from_millis(33));
            }
            assert!(movie.finish());
            let bytes = bytes.borrow();
            let atom = |name| bytes.windows(4).position(|p| p == name);
            for name in [b"ftyp", b"moov", b"mdat", b"avc1"] { assert!(atom(name).is_some()); }
            assert_eq!(atom(b"mp4a").is_some(), rate > 0);
            let mvhd = atom(b"mvhd").unwrap();
            let word = |p: usize| u32::from_be_bytes(bytes[p..p+4].try_into().unwrap());
            let duration = word(mvhd+20) as f64 / word(mvhd+16) as f64;
            assert!((0.9..1.1).contains(&duration));
            let mut aborted = open(Box::new(|_| panic!("published aborted movie")), &c).unwrap();
            assert!(aborted.write_video_nv21(&frame, w, h, 0));
            aborted.abort();
        }
    }

    #[test]
    fn synthetic_avc_encoder() {
        for (w, h) in [(640u32, 480u32), (1280u32, 720u32)] {
            let cfg = VideoEncConfig { w, h, fps: 30, bitrate: if w == 640 { 2_000_000 } else { 4_000_000 }, key_interval: 1 };
            let mut enc = video_encoder(&cfg).expect("VideoToolbox H.264 encoder");
            let mut y = vec![32u8; (w * h) as usize];
            let u = vec![110u8; (w * h / 4) as usize];
            let v = vec![140u8; (w * h / 4) as usize];
            for i in 0..30i64 {
                y.fill(32 + (i * 6) as u8);
                assert!(enc.encode_i420(&y, w as usize, &u, (w / 2) as usize, &v, (w / 2) as usize, i * 33_333_333));
            }
            enc.flush();
            let sps = enc.csd(0).expect("SPS csd-0");
            let pps = enc.csd(1).expect("PPS csd-1");
            assert!(sps.starts_with(&[0, 0, 0, 1]) && (sps[4] & 31) == 7);
            assert!(pps.starts_with(&[0, 0, 0, 1]) && (pps[4] & 31) == 8);
            let mut count = 0;
            let mut keys = 0;
            let mut last = -1i64;
            while let Some(pkt) = enc.pop() {
                assert!(pkt.data.starts_with(&[0, 0, 0, 1]));
                assert!(pkt.pts_us >= last);
                last = pkt.pts_us;
                if pkt.key { keys += 1; }
                count += 1;
            }
            assert!(count >= 25, "expected encoded frames, got {count}");
            assert!(keys >= 1, "expected at least one keyframe");
        }
    }

    #[test]
    fn synthetic_aac_encoder() {
        for (rate, ch) in [(44100u32, 2u32), (48000u32, 1u32)] {
            let mut enc = audio_encoder(&AudioEncConfig { rate, channels: ch, bitrate: 96_000 }).expect("AudioToolbox AAC encoder");
            let csd = enc.csd0().expect("AudioSpecificConfig");
            assert_eq!(csd.len(), 2);
            let samples = (rate * ch / 50) as usize;
            let pcm: Vec<i16> = (0..samples).map(|i| (8000.0 * (((i / ch as usize) as f64) * std::f64::consts::TAU * 440.0 / rate as f64).sin()) as i16).collect();
            for i in 0..25i64 {
                assert!(enc.encode_pcm(&pcm, i * 20_000));
            }
            enc.flush();
            let mut count = 0;
            let mut last = -1i64;
            while let Some(pkt) = enc.pop() {
                assert!(!pkt.data.is_empty());
                assert!(pkt.pts_us >= last);
                last = pkt.pts_us;
                count += 1;
            }
            assert!(count >= 15, "expected AAC packets, got {count}");
        }
    }
}
