use crate::heap::Ref;
use super::{camera, mic};
use crate::natives::lang::err;
use crate::vfs::FKind;
use crate::vm::*;

fn size(sizes: &[(u32, u32)], quality: i32) -> Option<(u32, u32)> {
    let small = (640, 480);
    let large = (1280, 720);
    let pair = match quality {
        0 if !sizes.contains(&small) => large,
        1 if !sizes.contains(&large) => small,
        0 | 4 => small,
        1 | 5 => large,
        _ => return None,
    };
    sizes.contains(&pair).then_some(pair)
}

fn profile(vm: &mut Vm, a: A) -> Option<(u32, u32, u32)> {
    if !vm.host.can_record_video() || !camera::enabled(vm) { return None; }
    let cameras = vm.host.cameras();
    let info = cameras.get(a.i(0) as usize)?;
    let (w, h) = size(&info.sizes, a.i(1))?;
    Some((w, h, info.capped_fps().min(30)))
}

pub fn register(n: &mut Nats) {
    media(n);
    n.class("Landroid/media/CamcorderProfile;");
    n.n("native_init", |_, _| Ok(0));
    n.n("native_has_camcorder_profile", |vm, a| Ok(profile(vm, a).is_some() as u64));
    n.n("native_get_camcorder_profile", |vm, a| {
        let q = a.i(1);
        let Some((w, h, fps)) = profile(vm, a) else { return Ok(0) };
        let k = vm.boot("Landroid/media/CamcorderProfile;");
        let o = vm.heap.new_obj(k);
        for (name, value) in [("quality", q as u32), ("duration", 30), ("fileFormat", 2), ("videoCodec", 2),
            ("videoFrameWidth", w), ("videoFrameHeight", h), ("videoFrameRate", fps), ("videoBitRate", if w == 640 { 2500000 } else { 5000000 }),
            ("audioCodec", 3), ("audioChannels", 1), ("audioSampleRate", 48000), ("audioBitRate", 96000)] {
            vm.set_field(o, name, value as u64);
        }
        Ok(o as u64)
    });
}

#[test]
fn profiles_only_for_available_sizes() {
    assert_eq!(size(&[], 0), None);
    assert_eq!(size(&[(640, 480)], 1), Some((640, 480)));
    assert_eq!(size(&[(640, 480)], 5), None);
    assert_eq!(size(&[(640, 480), (1280, 720)], 1), Some((1280, 720)));
    assert_eq!(size(&[(1920, 1080)], 6), None);
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Phase { #[default] Initial, Initialized, Configured, Prepared, Recording }

#[derive(Default)]
pub struct State {
    id: u64, owner: String, peer: u32, looper: u32, phase: Phase, camera: u64, video: bool, audio: bool, h264: bool, aac: bool,
    w: u32, h: u32, fps: u32, rotation: u32, bitrate: u32, rate: u32, ch: u32, audio_rate: u32,
    path: String, target: Option<crate::vfs::MovieTarget>, writer: Option<Box<dyn Movie>>, mic: bool,
    start: u64, last: Option<u64>, frames: u64, pcm: Vec<i16>, peak: u16, private: bool, duration: u64, limit: u64,
}

fn reset(id: u64, owner: String, peer: u32, looper: u32) -> State {
    State { id, owner, peer, looper, rate: 48000, ch: 1, audio_rate: 96000, ..Default::default() }
}

fn invalid<T>() -> Result<T, Trap> { err("Ljava/lang/IllegalStateException;", "Invalid recorder state") }
fn unsupported<T>() -> Result<T, Trap> { err("Ljava/lang/IllegalArgumentException;", "Unsupported recorder setting") }
fn failed<T>(vm: &mut Vm, reason: &'static str) -> Result<T, Trap> {
    vm.log(6, "MediaRecorder", reason);
    err("Ljava/io/IOException;", reason)
}

fn current(vm: &mut Vm, o: Ref) -> Result<&mut State, Trap> {
    let id = vm.get_field(o, "mNativeContext");
    let r = &mut vm.ext.fw.recorder;
    if id == 0 || id != r.id || r.owner != vm.ext.fw.pkg { return invalid(); }
    Ok(r)
}

fn configured(vm: &mut Vm, o: Ref) -> Result<&mut State, Trap> {
    let r = current(vm, o)?;
    if r.phase != Phase::Configured { return invalid(); }
    Ok(r)
}

fn allows_before_prepare(phase: Phase) -> bool {
    matches!(phase, Phase::Initial | Phase::Initialized | Phase::Configured)
}

fn before_prepare(vm: &mut Vm, o: Ref) -> Result<&mut State, Trap> {
    let r = current(vm, o)?;
    if !allows_before_prepare(r.phase) { return invalid(); }
    Ok(r)
}

pub fn using_mic(vm: &Vm) -> bool { vm.ext.fw.recorder.mic }

pub(super) fn using_video(vm: &Vm) -> bool { vm.ext.fw.recorder.video }

fn allowed(vm: &mut Vm) -> bool {
    (!using_video(vm) || (camera::enabled(vm) && camera::has_perm(vm))) && vm.ext.fw.recorder.owner == vm.ext.fw.pkg &&
        (!using_mic(vm) || (mic::enabled(vm) && mic::has_perm(vm)))
}

pub fn end(vm: &mut Vm, save: bool) -> bool {
    let r = &mut vm.ext.fw.recorder;
    if r.id == 0 { return false; }
    if r.mic { vm.host.mic_stop(); vm.host.mic_close(); }
    let video = r.video;
    let recording = r.phase == Phase::Recording;
    let writer = r.writer.take();
    *r = reset(r.id, std::mem::take(&mut r.owner), r.peer, r.looper);
    let Some(writer) = writer else { return false };
    if !save || !recording { writer.abort(); return false; }
    let ok = writer.finish();
    if ok { vm.log(4, "MediaRecorder", if video { "MP4 saved" } else { "M4A saved" }); } else { vm.log(6, "MediaRecorder", "Recording finalization or copy failed"); }
    ok
}

fn notify(vm: &mut Vm, info: u32) {
    let r = &vm.ext.fw.recorder;
    let (peer, l) = (r.peer, r.looper as usize);
    let ok = end(vm, info != 0);
    if peer == 0 || l == 0 || l >= vm.ext.fw.loopers.len() { return; }
    let g = vm.global(vm.globals[peer as usize]);
    let args = if ok { vec![2, info, 0, 0] } else { vec![1, 1, 0, 0] };
    vm.ext.fw.loopers[l].cbs.push_back(super::os::Cb::Call(g, "Landroid/media/MediaRecorder;",
        "postEventFromNative(Ljava/lang/Object;IIILjava/lang/Object;)V", args));
    super::os::wake_looper(vm, l as u32);
}

fn valid_sources(r: &State) -> bool {
    (r.video || r.audio) && r.audio == r.aac && r.video == r.h264 &&
        (if r.video { r.camera != 0 && r.w != 0 && r.h != 0 && r.fps != 0 }
         else { r.camera == 0 && r.w == 0 && r.h == 0 && r.fps == 0 })
}

fn prepare(vm: &mut Vm, o: Ref) -> NRes {
    let r = configured(vm, o)?;
    if !valid_sources(r) || r.target.is_none() { return invalid(); }
    let (id, w, h, fps, audio) = (r.camera, r.w, r.h, r.fps, r.audio);
    if !allowed(vm) { return err("Ljava/lang/SecurityException;", "Camera permission denied"); }
    if id != 0 && !camera::ready(vm, id, w, h, fps) { return failed(vm, "Camera format unavailable"); }
    let sound = audio && mic::enabled(vm);
    if (!sound && id == 0) || (sound && (!mic::has_perm(vm) || mic::busy(vm))) { return failed(vm, "Microphone denied or busy"); }
    let r = &mut vm.ext.fw.recorder;
    let c = MovieConfig { w, h, fps, rotation: r.rotation, bitrate: if r.bitrate == 0 { 3000000 } else { r.bitrate },
        rate: if sound { r.rate } else { 0 }, channels: if sound { r.ch } else { 0 }, limit: r.limit, audio_bitrate: r.audio_rate };
    r.writer = vm.host.movie_open(r.target.take().unwrap(), &c);
    if r.writer.is_none() { return failed(vm, "Media writer failed to open"); }
    r.audio = sound;
    r.phase = Phase::Prepared;
    Ok(0)
}

fn start(vm: &mut Vm, o: Ref) -> NRes {
    let r = current(vm, o)?;
    if r.phase != Phase::Prepared { return invalid(); }
    let (audio, rate, ch, id, w, h, fps) = (r.audio, r.rate, r.ch, r.camera, r.w, r.h, r.fps);
    if !allowed(vm) || (id != 0 && !camera::ready(vm, id, w, h, fps)) { end(vm, false); return invalid(); }
    if audio {
        if !mic::enabled(vm) || !mic::has_perm(vm) || mic::busy(vm) { end(vm, false); return invalid(); }
        if vm.host.mic_open(rate, ch) != Ok((rate, ch)) || vm.host.mic_start().is_err() {
            vm.host.mic_close(); end(vm, false); return err("Ljava/lang/RuntimeException;", "Microphone unavailable");
        }
    }
    let r = &mut vm.ext.fw.recorder;
    r.mic = audio;
    if id == 0 {
        vm.log(4, "MediaRecorder", &format!("Recording M4A at {rate} Hz, channels={ch}"));
    } else {
        if let Err(e) = camera::start_preview(vm, id as i64) {
            end(vm, false);
            vm.log(6, "MediaRecorder", "Camera start failed");
            return Err(e);
        }
        vm.log(4, "MediaRecorder", &format!("Recording {w}x{h} at {fps} fps, audio={audio}"));
    }
    let r = &mut vm.ext.fw.recorder;
    r.start = vm.host.now();
    r.phase = Phase::Recording;
    Ok(0)
}

pub fn tick(vm: &mut Vm) {
    if vm.ext.fw.recorder.phase != Phase::Recording { return; }
    if !allowed(vm) { notify(vm, 0); return; }
    let r = &mut vm.ext.fw.recorder;
    let elapsed = vm.host.now().saturating_sub(r.start);
    if r.video && elapsed.saturating_sub(r.last.unwrap_or(0)) > 3_000_000_000 { notify(vm, 0); return; }
    if r.duration != 0 && elapsed >= r.duration { notify(vm, 800); return; }
    if r.limit != 0 && r.writer.as_ref().unwrap().near_limit() { notify(vm, 801); return; }
    if !r.mic { return; }
    let pts = r.frames * 1_000_000_000 / r.rate as u64;
    if elapsed.saturating_sub(pts) > 3_000_000_000 { notify(vm, 0); return; }
    // Keep one pending block with its original timestamp until accepted or the lag limit above.
    if r.pcm.is_empty() {
        let Ok(n) = vm.host.mic_pull(&mut r.pcm) else { notify(vm, 0); return };
        if n != r.pcm.len() || n % r.ch as usize != 0 { notify(vm, 0); return; }
        if n == 0 { return; }
        r.peak = r.peak.max(r.pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
    }
    match r.writer.as_mut().unwrap().write_audio_pcm(&r.pcm, pts) {
        AudioWrite::Written => {
            r.frames += r.pcm.len() as u64 / r.ch as u64;
            r.pcm.clear();
        }
        AudioWrite::Busy => {}
        AudioWrite::Failed => notify(vm, 0),
    }
}

pub fn frame(vm: &mut Vm, buf: &[u8], w: u32, h: u32) {
    let r = &mut vm.ext.fw.recorder;
    if !r.video || r.phase != Phase::Recording { return; }
    let pts = vm.host.now().saturating_sub(r.start);
    // A camera can run faster than the selected recording rate.
    if r.last.is_some_and(|last| pts.saturating_sub(last) < 900_000_000 / r.fps as u64) { return; }
    r.last = Some(pts);
    if !r.writer.as_mut().unwrap().write_video_nv21(buf, w, h, pts) { notify(vm, 0); }
}

fn parameter(r: &mut State, s: &str) -> NRes {
    let Some((key, value)) = s.split_once('=') else { return unsupported() };
    let Ok(v) = value.parse::<u32>() else { return unsupported() };
    match key {
        "video-param-rotation-angle-degrees" if matches!(v, 0 | 90 | 180 | 270) => r.rotation = v,
        "video-param-encoding-bitrate" if (64000..=50000000).contains(&v) => r.bitrate = v,
        "audio-param-encoding-bitrate" if (16000..=256000).contains(&v) => r.audio_rate = v,
        "audio-param-sampling-rate" if matches!(v, 44100 | 48000) => r.rate = v,
        "audio-param-number-of-channels" if matches!(v, 1 | 2) => r.ch = v,
        _ => return unsupported(),
    }
    Ok(0)
}

fn storage(path: &str) -> bool {
    if !path.starts_with('/') || path.split('/').any(|part| part == "..") { return false; }
    let path = crate::vfs::norm(path);
    path.starts_with("/storage/emulated/0/") || path.starts_with("/sdcard/")
}

#[test]
fn audio_only_sources() {
    let mut r = reset(1, String::new(), 0, 0);
    r.audio = true;
    assert!(!valid_sources(&r));
    r.aac = true;
    assert!(valid_sources(&r));
    r.video = true;
    assert!(!valid_sources(&r));
}

#[test]
fn recorder_settings_and_storage() {
    let mut r = reset(1, String::new(), 0, 0);
    assert!(parameter(&mut r, "video-param-rotation-angle-degrees=90").is_ok());
    assert_eq!(r.rotation, 90);
    assert!(parameter(&mut r, "video-param-rotation-angle-degrees=45").is_err());
    assert!(parameter(&mut r, "audio-param-number-of-channels=0").is_err());
    assert!(parameter(&mut r, "audio-param-sampling-rate=44100").is_ok());
    for phase in [Phase::Initial, Phase::Initialized, Phase::Configured] {
        assert!(allows_before_prepare(phase));
    }
    for phase in [Phase::Prepared, Phase::Recording] {
        assert!(!allows_before_prepare(phase));
    }
    assert!(storage("/sdcard/DCIM/out.mp4"));
    assert!(storage("/storage/emulated/0/Movies/out.mp4"));
    for p in ["/sdcard/../data/private", "/storage/emulated/01/file", "/data/file", "sdcard/out.mp4"] {
        assert!(!storage(p));
    }
}

fn media(n: &mut Nats) {
    n.class("Landroid/media/MediaRecorder;");
    n.n("native_init", |_, _| Ok(0));
    n.n("native_setup", |vm, a| {
        if !vm.ext.fw.recorder.owner.is_empty() { return invalid(); }
        let id = vm.ext.fw.recorder.id.wrapping_add(1).max(1);
        let l = super::os::looper_of(vm);
        let peer = vm.global(a.r(1));
        vm.ext.fw.recorder = reset(id, vm.ext.fw.pkg.clone(), peer, if l == 0 { vm.ext.fw.main_looper } else { l });
        vm.set_field(a.r(0), "mNativeContext", id);
        Ok(0)
    });
    for name in ["release", "native_finalize"] {
        n.n(name, |vm, a| {
            if current(vm, a.r(0)).is_ok() {
                end(vm, true);
                let peer = std::mem::take(&mut vm.ext.fw.recorder.peer);
                if peer != 0 { vm.drop_global(peer); }
                vm.ext.fw.recorder.owner.clear();
            }
            vm.set_field(a.r(0), "mNativeContext", 0);
            Ok(0)
        });
    }
    n.n("native_reset", |vm, a| { current(vm, a.r(0))?; end(vm, false); Ok(0) });
    n.n("setCamera", |vm, a| {
        if a.r(1) == 0 { return unsupported(); }
        let id = vm.get_field(a.r(1), "mNativeContext");
        let r = current(vm, a.r(0))?;
        if r.phase != Phase::Initial || id == 0 { return invalid(); }
        r.camera = id;
        Ok(0)
    });
    n.n("setVideoSource", |vm, a| {
        let r = current(vm, a.r(0))?;
        if !matches!(r.phase, Phase::Initial | Phase::Initialized) || r.video { return invalid(); }
        if a.i(1) != 1 { return unsupported(); }
        r.video = true; r.phase = Phase::Initialized; Ok(0)
    });
    n.n("setAudioSource", |vm, a| {
        let r = current(vm, a.r(0))?;
        if !matches!(r.phase, Phase::Initial | Phase::Initialized) || r.audio { return invalid(); }
        if !matches!(a.i(1), 0 | 1 | 5) { return unsupported(); }
        r.audio = true; r.phase = Phase::Initialized; Ok(0)
    });
    n.n("setOutputFormat", |vm, a| {
        let r = current(vm, a.r(0))?;
        if r.phase != Phase::Initialized || !(r.video || r.audio) { return invalid(); }
        if a.i(1) != 2 { return unsupported(); }
        r.phase = Phase::Configured; Ok(0)
    });
    n.n("setVideoEncoder", |vm, a| {
        let r = configured(vm, a.r(0))?;
        if a.i(1) != 2 { return unsupported(); }
        r.h264 = true; Ok(0)
    });
    n.n("setAudioEncoder", |vm, a| {
        let r = configured(vm, a.r(0))?;
        if !r.audio { return invalid(); }
        if a.i(1) != 3 { return unsupported(); }
        r.aac = true; Ok(0)
    });
    n.n("setVideoSize", |vm, a| {
        let r = configured(vm, a.r(0))?;
        if !matches!((a.i(1), a.i(2)), (640,480) | (1280,720)) { return unsupported(); }
        (r.w, r.h) = (a.i(1) as u32, a.i(2) as u32); Ok(0)
    });
    n.n("setVideoFrameRate", |vm, a| {
        let r = configured(vm, a.r(0))?;
        if !(1..=30).contains(&a.i(1)) { return unsupported(); }
        r.fps = a.i(1) as u32; Ok(0)
    });
    n.n("setParameter", |vm, a| {
        let s = vm.str_get(a.r(1));
        parameter(before_prepare(vm, a.r(0))?, &s)
    });
    n.n("setMaxDuration", |vm, a| { configured(vm, a.r(0))?.duration = a.i(1).max(0) as u64 * 1000000; Ok(0) });
    n.n("setMaxFileSize", |vm, a| { configured(vm, a.r(0))?.limit = a.j(1).max(0) as u64; Ok(0) });
    n.n("setPrivacySensitive", |vm, a| { current(vm, a.r(0))?.private = a.i(1) != 0; Ok(0) });
    n.n("isPrivacySensitive", |vm, a| Ok(current(vm, a.r(0))?.private as u64));
    n.n("_setOutputFile", |vm, a| {
        configured(vm, a.r(0))?;
        let fd = crate::natives::io::fd_int(vm, a.r(1));
        let Ok(file) = vm.ext.files.get(fd) else { return failed(vm, "Missing output descriptor") };
        let f = file.borrow();
        let FKind::File(h) = f.kind else { return failed(vm, "Not a regular file") };
        if !matches!(f.flags & 3, 1 | 2) || !storage(&f.path) { return failed(vm, "Output is not writable guest storage"); }
        let Some(out) = vm.ext.files.fs.movie_target(h) else { return failed(vm, "Host rejected output descriptor") };
        vm.ext.fw.recorder.path = crate::vfs::norm(&f.path);
        vm.ext.fw.recorder.target = Some(out);
        Ok(0)
    });
    n.n("_prepare", |vm, a| {
        let path = configured(vm, a.r(0))?.path.clone();
        if path.is_empty() { return failed(vm, "Missing output path"); }
        let c = vm.boot("Ltinydroid/Media;");
        let Some(m) = vm.lookup_method(c, Vm::sig_of("movieOutput", "(Ljava/lang/String;)Z")) else { return failed(vm, "Media service needs updated DEX") };
        let name = vm.str_new(&path);
        Err(Trap::call(m, &[name]).then(|vm, st, result| {
            let checked = vm.str_get(st[1]);
            if result.map_err(Trap::Throw)? == 0 || configured(vm, st[0])?.path != checked {
                vm.log(6, "MediaRecorder", "Storage permission denied");
                return err("Ljava/lang/SecurityException;", "No write access to recording");
            }
            prepare(vm, st[0])
        }, &[a.r(0), name], 3))
    });
    n.n("start", |vm, a| start(vm, a.r(0)));
    n.n("stop", |vm, a| {
        if current(vm, a.r(0))?.phase != Phase::Recording { return invalid(); }
        if !end(vm, true) { return err("Ljava/lang/RuntimeException;", "Recording failed"); }
        Ok(0)
    });
    n.n("getMaxAmplitude", |vm, a| {
        let r = current(vm, a.r(0))?;
        if !r.mic { return invalid(); }
        Ok(std::mem::take(&mut r.peak) as u64)
    });
    for name in ["pause", "resume", "getSurface"] { n.n(name, |_, _| invalid()); }
}

#[test]
fn busy_writer_retries_same_pcm_and_timestamp() {
    struct Mic(bool);
    impl Host for Mic {
        fn now(&self) -> u64 { 20_000_000 }
        fn wall_ms(&self) -> i64 { 0 }
        fn log(&mut self, _: i32, _: &str, _: &str) {}
        fn random(&mut self, b: &mut [u8]) { b.fill(0); }
        fn mic_pull(&mut self, out: &mut Vec<i16>) -> Result<usize, String> {
            assert!(!self.0);
            self.0 = true;
            out.extend([3, -4]);
            Ok(2)
        }
    }
    struct Sink(bool);
    impl Movie for Sink {
        fn near_limit(&self) -> bool { false }
        fn write_video_nv21(&mut self, _: &[u8], _: u32, _: u32, _: u64) -> bool { unreachable!() }
        fn write_audio_pcm(&mut self, samples: &[i16], pts: u64) -> AudioWrite {
            assert_eq!(samples, &[3, -4]);
            assert_eq!(pts, 0);
            if std::mem::replace(&mut self.0, true) { AudioWrite::Written } else { AudioWrite::Busy }
        }
        fn finish(self: Box<Self>) -> bool { unreachable!() }
        fn abort(self: Box<Self>) { unreachable!() }
    }
    let mut vm = Vm::new(Box::new(Mic(false)));
    vm.props.push(("tinydroid.mic".into(), "true".into()));
    vm.ext.fw.pkg = "android".into();
    vm.ext.fw.recorder = State { phase: Phase::Recording, mic: true, writer: Some(Box::new(Sink(false))),
        ..reset(1, "android".into(), 0, 0) };
    tick(&mut vm);
    assert_eq!(vm.ext.fw.recorder.frames, 0);
    tick(&mut vm);
    assert_eq!(vm.ext.fw.recorder.frames, 2);
    assert!(vm.ext.fw.recorder.pcm.is_empty());
}
