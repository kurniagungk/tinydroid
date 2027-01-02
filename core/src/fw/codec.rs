//! The runtime's side of java/tinydroid/Codec.java, and the way natives of the framework's
//! media classes get there.
use super::view::*;
use crate::class::*;
use crate::gfx::paint::Bmp;
use crate::video::*;
use crate::vm::*;
use std::rc::Rc;

/// Answer a native method with the static Java method of the same name in a class of ours.
fn java(vm: &mut Vm, a: A) -> NRes { ours(vm, a, "Ltinydroid/Codec;") }
fn player(vm: &mut Vm, a: A) -> NRes { ours(vm, a, "Ltinydroid/Player;") }
fn extract(vm: &mut Vm, a: A) -> NRes { ours(vm, a, "Ltinydroid/Extract;") }
fn mux(vm: &mut Vm, a: A) -> NRes { ours(vm, a, "Ltinydroid/Muxer;") }
fn meta(vm: &mut Vm, a: A) -> NRes { ours(vm, a, "Ltinydroid/Meta;") }
pub fn ours(vm: &mut Vm, a: A, class: &str) -> NRes {
    let m = vm.cm;
    let to = match vm.ext.fw.java.get(&m) { Some(t) => *t, None => {
        let n = String::from_utf8_lossy(vm.mname(m)).into_owned();
        let d = String::from_utf8_lossy(&vm.mdesc(m)).into_owned();
        let d = if vm.mth(m).access() & ACC_STATIC != 0 { d } else { format!("({}{}", String::from_utf8_lossy(vm.cls(vm.mth(m).class).desc()), &d[1..]) };
        let c = vm.boot(class);
        let t = vm.method(c, &n, &d);
        vm.ext.fw.java.insert(m, t);
        t
    } };
    let c = vm.mth(to).class;
    let t = vm.t();
    vm.ensure_init(t, c)?;
    let n: usize = vm.mshorty(to)[1..].iter().map(|c| if matches!(c, b'J' | b'D') { 2 } else { 1 }).sum();
    let args: Vec<u32> = (0..n).map(|i| a.u(i)).collect();
    Err(Trap::call(to, &args))
}
fn dec(h: i64) -> &'static mut Decoder { unsafe { &mut *(h as usize as *mut Decoder) } }
fn pic(h: i64) -> &'static Rc<Shot> { unsafe { &*(h as usize as *const Rc<Shot>) } }
type EncQueue = Rc<std::cell::RefCell<std::collections::VecDeque<(Rc<Bmp>, i64)>>>;
struct EncState { enc: Box<dyn VideoEncoder>, q: EncQueue, surf: SurfRc }
fn enc(h: i64) -> &'static mut EncState { unsafe { &mut *(h as usize as *mut EncState) } }
pub fn register(n: &mut Nats) {
    n.class("Landroid/media/MediaCodecList;");
    for s in ["native_init", "native_getCodecCount", "getCodecName", "getCanonicalName", "getAttributes", "getSupportedTypes", "findCodecByName", "native_getGlobalSettings", "getCodecCapabilities"] { n.n(s, java); }
    n.class("Landroid/media/MediaCodec;");
    for s in ["native_init", "native_setup", "native_finalize", "native_release", "native_reset", "native_setCallback", "native_enableOnFrameRenderedListener", "native_configure", "native_setSurface", "native_setInputSurface", "createInputSurface", "signalEndOfInputStream", "native_start", "native_stop", "native_flush",
        "native_dequeueInputBuffer", "native_queueInputBuffer", "native_dequeueOutputBuffer", "releaseOutputBuffer(IZZJ)V", "getBuffer", "getBuffers", "getImage", "getFormatNative", "getOutputFormatNative", "native_getMetrics", "getOwnCodecInfo", "getCanonicalName"] { n.n(s, java); }
    n.n("setParameters([Ljava/lang/String;[Ljava/lang/Object;)V", |_, _| Ok(0));
    n.n("setVideoScalingMode", |_, _| Ok(0));
    // a persistent input surface is made before any codec exists; it is an encoder shaped surface with nothing attached yet
    n.n("native_createPersistentInputSurface", |vm, _| { let c = vm.boot("Landroid/media/MediaCodec$PersistentSurface;"); let t = vm.t(); vm.ensure_init(t, c)?; let o = vm.heap.new_obj(c); let s = Surf::aside(vm, "EncoderInput", 0, 0); let h = crate::handle(Rc::new(std::cell::RefCell::new(s))); let m = vm.method(c, "<init>", "()V"); Err(Trap::call(m, &[o]).then(|vm, st, _| { vm.set_field(st[0], "mNativeObject", st[1] as u64 | (st[2] as u64) << 32); Ok(st[0] as u64) }, &[o, h as u32, (h >> 32) as u32], 1)) });
    n.n("native_releasePersistentInputSurface", |_, _| Ok(0));

    n.class("Landroid/media/MediaPlayer;");
    n.n("native_init", |_, _| Ok(0));
    for s in ["_getAudioStreamType", "_notifyAt", "_pause", "_prepare", "_release", "_reset", "_seekTo", "_setAudioStreamType", "_setAuxEffectSendLevel", "_setDataSource(Landroid/media/MediaDataSource;)V", "_setDataSource(Ljava/io/FileDescriptor;JJ)V", "_setVideoSurface", "_setVolume", "_start", "_stop",
        "nativeSetDataSource", "native_applyVolumeShaper", "native_enableDeviceCallback", "native_finalize", "native_getMetadata", "native_getMetrics", "native_getRoutedDeviceId", "native_getVolumeShaperState", "native_invoke", "native_setMetadataFilter", "native_setOutputDevice", "native_setRetransmitEndpoint",
        "native_setup", "setParameter", "attachAuxEffect", "getAudioSessionId", "getCurrentPosition", "getDuration", "getPlaybackParams", "getSyncParams", "getVideoHeight", "getVideoWidth", "isLooping", "isPlaying", "prepareAsync", "setAudioSessionId", "setLooping(Z)V", "setNextMediaPlayer", "setPlaybackParams", "setSyncParams"] { n.n(s, player); }

    n.class("Landroid/media/MediaExtractor;");
    n.n("native_init", |_, _| Ok(0));
    for s in ["getFileFormatNative", "getTrackFormatNative", "nativeSetDataSource", "nativeSetMediaCas", "native_finalize", "native_getAudioPresentations", "native_getMetrics", "native_setup", "advance", "getCachedDuration", "getSampleCryptoInfo", "getSampleFlags", "getSampleSize", "getSampleTime",
        "getSampleTrackIndex", "getTrackCount", "hasCacheReachedEndOfStream", "readSampleData", "release", "seekTo", "selectTrack", "setDataSource(Landroid/media/MediaDataSource;)V", "setDataSource(Ljava/io/FileDescriptor;JJ)V", "unselectTrack"] { n.n(s, extract); }

    n.class("Landroid/media/MediaMuxer;");
    for s in ["nativeSetup", "nativeRelease", "nativeStart", "nativeStop", "nativeAddTrack", "nativeSetOrientationHint", "nativeSetLocation", "nativeWriteSampleData"] { n.n(s, mux); }

    n.class("Landroid/media/MediaMetadataRetriever;");
    n.n("native_init", |_, _| Ok(0));
    for s in ["_setDataSource", "setDataSource(Ljava/io/FileDescriptor;JJ)V", "nativeExtractMetadata", "getEmbeddedPicture(I)[B", "native_setup", "native_finalize", "release",
        "_getFrameAtTime", "_getFrameAtIndex", "_getImageAtIndex", "getThumbnailImageAtIndex"] { n.n(s, meta); }

    n.class("Ltinydroid/Codec;");
    n.n("open", |_, a| Ok(crate::handle(if a.u(0) == 1 { Decoder::hevc() } else { Decoder::new() })));
    n.n("fits", |_, a| { let d = dec(a.j(0)); Ok(if d.size().is_some() { 1 } else if d.bad() > 0 { -1i64 as u64 } else { 0 }) });
    n.n("close", |_, a| { unsafe { drop(Box::from_raw(dec(a.j(0)))) } Ok(0) });
    n.n("push", |_, a| { dec(a.j(0)).push(unsafe { std::slice::from_raw_parts(a.j(2) as usize as *const u8, a.u(4) as usize) }, a.j(5)); Ok(0) });
    n.n("work", |_, a| Ok(dec(a.j(0)).work(a.u(2) as usize) as u64));
    n.n("due", |_, a| Ok(dec(a.j(0)).due() as u64));
    n.n("drain", |_, a| { dec(a.j(0)).drain(); Ok(0) });
    n.n("flush", |_, a| { dec(a.j(0)).flush(); Ok(0) });
    n.n("next", |_, a| Ok(dec(a.j(0)).frame().map_or(0, crate::handle)));
    n.n("time", |_, a| Ok(pic(a.j(0)).pts as u64));
    n.n("size", |vm, a| { let f = pic(a.j(0)); let c = f.crop; Ok(vm.arr_ints(&[f.w as i32, f.h as i32, c[0] as i32, c[1] as i32, c[2] as i32, c[3] as i32]) as u64) });
    n.n("want", |_, a| { pic(a.j(0)).want(); Ok(0) });
    // as a bitmap, which holds on to the picture
    n.n("picture", |vm, a| { let f = pic(a.j(0)).clone(); f.look(); super::graphics::new_bitmap(vm, Bmp::video(f), 160, None, false) });
    n.n("free(J)V", |_, a| { unsafe { drop(Box::from_raw(a.j(0) as usize as *mut Rc<Shot>)) } Ok(0) });
    n.n("show(JLandroid/view/Surface;JI)V", |vm, a| {
        let h = vm.get_field(a.r(2), "mNativeObject") as usize;
        if h == 0 { return Ok(0); }
        let s = unsafe { &*(h as *const SurfRc) }.clone();
        let now = vm.host.now();
        // an app that looks at every picture is given the time for it
        if s.borrow().line.as_ref().is_some_and(|l| l.full(now)) { vm.t().wake_at = now + 1_000_000; return Err(Trap::Block(Wait::Sleep)); }
        // an ImageReader gets it as it is
        let turn = if s.borrow().line.is_some() { 0 } else { (a.i(5) / 90) as u8 & 3 };
        let f = pic(a.j(0));
        queue_at(vm, &s, Rc::new(Bmp::video(if turn != 0 { f.turned(turn) } else { f.clone() })), a.j(3));
        Ok(0)
    });
    n.n("beat", |vm, a| Ok(super::pulse::near(vm, a.j(0).max(0) as u64)));
    n.n("every", |vm, _| { super::pulse::next(vm); Ok(vm.ext.fw.pulse.every()) });
    n.n("rest(Landroid/view/Surface;)V", |vm, a| { let h = if a.r(0) == 0 { 0 } else { vm.get_field(a.r(0), "mNativeObject") as usize }; if h != 0 { super::view::rest(unsafe { &*(h as *const SurfRc) }); } Ok(0) });
    n.n("copy", |vm, a| {
        let f = pic(a.j(0));
        f.look();
        let p = vm.get_field(a.r(2), "address") as usize;
        let [l, t, w, h] = f.crop;
        if (vm.get_field(a.r(2), "capacity") as usize) < w * h * 3 / 2 { return Ok(0); }
        let o = unsafe { std::slice::from_raw_parts_mut(p as *mut u8, w * h * 3 / 2) };
        let mut at = 0;
        for k in 0..3 { let s = (k > 0) as usize; let (b, st) = f.plane(k); for y in 0..h >> s { let n = w >> s; o[at..at + n].copy_from_slice(&f.px[b + ((t >> s) + y) * st + (l >> s)..][..n]); at += n; } }
        Ok(at as u64)
    });
    n.n("canEncodeVideo", |vm, _| Ok(vm.host.can_encode_video() as u64));
    n.n("encOpen", |vm, a| {
        let c = VideoEncConfig { w: a.u(0), h: a.u(1), fps: a.u(2), bitrate: a.u(3), key_interval: a.u(4) };
        let Some(enc) = vm.host.video_encoder(&c) else { return Ok(0) };
        let q: EncQueue = Rc::new(std::cell::RefCell::new(std::collections::VecDeque::new()));
        let mut s = Surf::aside(vm, "EncoderInput", c.w as i32, c.h as i32);
        s.enc = Some(q.clone());
        let surf = Rc::new(std::cell::RefCell::new(s));
        Ok(crate::handle(EncState { enc, q, surf }))
    });
    n.n("encSurface", |vm, a| {
        let e = enc(a.j(0));
        let h = crate::handle(e.surf.clone());
        let c = vm.boot("Landroid/view/Surface;");
        super::os::mk(vm, c, "(J)V", &[h as u32, (h >> 32) as u32])
    });
    n.n("encAttach", |vm, a| {
        let e = enc(a.j(0));
        let h = vm.get_field(a.r(2), "mNativeObject") as usize;
        if h == 0 { return crate::natives::lang::err("Ljava/lang/IllegalArgumentException;", "Released input surface"); }
        let s = unsafe { &*(h as *const SurfRc) };
        let mut m = s.borrow_mut();
        if m.enc.is_some() { return crate::natives::lang::err("Ljava/lang/IllegalStateException;", "Input surface already attached"); }
        m.enc = Some(e.q.clone());
        m.w = a.i(3);
        m.h = a.i(4);
        e.surf = s.clone();
        Ok(0)
    });
    n.n("encStep", |_, a| {
        let e = enc(a.j(0));
        let Some((b, stamp)) = e.q.borrow_mut().pop_front() else { return Ok(0) };
        let Some(f) = &b.yuv else { return Ok(0) };
        f.look();
        let [cl, ct, cw, ch] = f.crop;
        let (y0, ys) = f.plane(0);
        let (u0, us) = f.plane(1);
        let (v0, vs) = f.plane(2);
        let y_off = y0 + ct * ys + cl;
        let u_off = u0 + (ct >> 1) * us + (cl >> 1);
        let v_off = v0 + (ct >> 1) * vs + (cl >> 1);
        let need_y = ys * ch.saturating_sub(1) + cw;
        let need_u = us * (ch >> 1).saturating_sub(1) + (cw >> 1);
        let need_v = vs * (ch >> 1).saturating_sub(1) + (cw >> 1);
        if y_off + need_y > f.px.len() || u_off + need_u > f.px.len() || v_off + need_v > f.px.len() { return Ok(0); }
        let ok = e.enc.encode_i420(&f.px[y_off..], ys, &f.px[u_off..], us, &f.px[v_off..], vs, stamp);
        Ok(if ok { 1 } else { (-1i64) as u64 })
    });
    n.n("encCsd", |vm, a| {
        let Some(b) = enc(a.j(0)).enc.csd(a.u(2) as usize) else { return Ok(0) };
        Ok(vm.arr_bytes(&b) as u64)
    });
    n.n("encNext", |vm, a| {
        let Some(pkt) = enc(a.j(0)).enc.pop() else { return Ok(0) };
        let meta = a.r(2);
        if meta != 0 && vm.heap.len(meta) >= 2 {
            vm.heap.w64(meta, 8, pkt.pts_us as u64);
            vm.heap.w64(meta, 16, if pkt.key { 1 } else { 0 });
        }
        Ok(vm.arr_bytes(&pkt.data) as u64)
    });
    n.n("encFlush", |_, a| { enc(a.j(0)).enc.flush(); Ok(0) });
    n.n("encClose", |_, a| {
        let h = a.j(0);
        if h != 0 {
            let e = unsafe { Box::from_raw(h as usize as *mut EncState) };
            e.surf.borrow_mut().enc = None;
        }
        Ok(0)
    });
    fn aenc(h: i64) -> &'static mut Box<dyn AudioEncoder> { unsafe { &mut *(h as usize as *mut Box<dyn AudioEncoder>) } }
    n.n("canEncodeAudio", |vm, _| Ok(vm.host.can_encode_audio() as u64));
    n.n("aencOpen", |vm, a| {
        let c = AudioEncConfig { rate: a.u(0), channels: a.u(1), bitrate: a.u(2) };
        Ok(vm.host.audio_encoder(&c).map_or(0, crate::handle))
    });
    n.n("aencPush", |_, a| {
        let ptr = a.j(2) as usize as *const i16;
        let samples = a.u(4) as usize / 2;
        if ptr.is_null() || samples == 0 { return Ok(1); }
        let pcm = unsafe { std::slice::from_raw_parts(ptr, samples) };
        Ok(aenc(a.j(0)).encode_pcm(pcm, a.j(5)) as u64)
    });
    n.n("aencCsd", |vm, a| {
        let Some(b) = aenc(a.j(0)).csd0() else { return Ok(0) };
        Ok(vm.arr_bytes(&b) as u64)
    });
    n.n("aencNext", |vm, a| {
        let Some(pkt) = aenc(a.j(0)).pop() else { return Ok(0) };
        let meta = a.r(2);
        if meta != 0 && vm.heap.len(meta) >= 1 { vm.heap.w64(meta, 8, pkt.pts_us as u64); }
        Ok(vm.arr_bytes(&pkt.data) as u64)
    });
    n.n("aencFlush", |_, a| { aenc(a.j(0)).flush(); Ok(0) });
    n.n("aencClose", |_, a| { let h = a.j(0); if h != 0 { unsafe { drop(Box::from_raw(h as usize as *mut Box<dyn AudioEncoder>)); } } Ok(0) });
}
