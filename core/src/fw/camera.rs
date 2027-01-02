// Some texts follow Android (Apache-2.0), see NOTICE
//! Android Camera1 (`android.hardware.Camera`) backed by the host trait.
//! Disabled unless `tinydroid.camera=true` and the app holds `android.permission.CAMERA`.
use super::os::{wake_looper, Cb};
use super::view::{native_of, queue_at, sf_of, SurfRc};
use crate::gfx::paint::Bmp;
use crate::natives::lang::err;
use crate::video::Frame;
use crate::vm::*;
use std::collections::VecDeque;
use std::rc::Rc;

// Android Camera.java constants verified against the Android 11 system image.
const CAMERA_FACING_BACK: i32 = 0;
const CAMERA_FACING_FRONT: i32 = 1;
const CAMERA_MSG_ERROR: i32 = 1;
const CAMERA_MSG_SHUTTER: i32 = 2;
const CAMERA_MSG_FOCUS: i32 = 4;
const CAMERA_MSG_PREVIEW_FRAME: i32 = 16;
const CAMERA_MSG_COMPRESSED_IMAGE: i32 = 256;
const CAMERA_ERROR_UNKNOWN: i32 = 1;
const CAMERA_ERROR_EVICTED: i32 = 2;
const CAMERA_ERROR_SERVER_DIED: i32 = 100;

const EACCES: i32 = -13;
const EBUSY: i32 = -16;
const ENODEV: i32 = -19;

const MAX_FPS: u32 = 30;
const DEFAULT_SIZES: [(u32, u32); 2] = [(640, 480), (1280, 720)];

/// Metadata describing a host camera exposed through `Host::cameras`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CamInfo {
    pub id: u32,
    pub name: String,
    pub front: bool,
    pub orientation: i32,
    pub sizes: Vec<(u32, u32)>,
    pub max_fps: u32,
    pub autofocus: bool,
}

impl CamInfo {
    pub fn supported_sizes(&self) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = self.sizes.iter().copied().filter(|(w, h)| *w >= 16 && *h >= 16 && w & 1 == 0 && h & 1 == 0).collect();
        if out.is_empty() { out.extend_from_slice(&DEFAULT_SIZES); }
        out.sort_by_key(|(w, h)| (*w * *h, *w));
        out.dedup();
        out
    }
    pub fn preferred_size(&self) -> (u32, u32) {
        let sizes = self.supported_sizes();
        for pref in DEFAULT_SIZES {
            if sizes.contains(&pref) { return pref; }
        }
        sizes[0]
    }
    pub fn capped_fps(&self) -> u32 { self.max_fps.clamp(1, MAX_FPS) }
}

/// Active Camera1 session state stored inside `Fw`.
struct Session {
    host_id: u32,
    info: CamInfo,
    weak: u32,
    looper: u32,
    preview_w: u32,
    preview_h: u32,
    picture_w: u32,
    picture_h: u32,
    fps: u32,
    jpeg_quality: i32,
    rotation: i32,
    display_rot: i32,
    focus_mode: String,
    previewing: bool,
    cb_on: bool,
    with_buffer: bool,
    bufs: VecDeque<u32>,
    surf: Option<SurfRc>,
    take_pending: i32,
    nv21: Vec<u8>,
    frame_w: u32,
    frame_h: u32,
    frame_pts: i64,
    has_frame: bool,
    focus_pending: bool,
}

#[derive(Default)]
pub struct State {
    active: Option<Session>,
    pub(super) modern: Option<super::camera_device::Device>,
    pub(super) next_device: i64,
}

/// Camera is opt-in and off by default.
pub fn enabled(vm: &Vm) -> bool {
    vm.props.iter().any(|(k, v)| k == "tinydroid.camera" && v == "true")
}

/// Respect Android runtime `CAMERA` permission stored in `/data/system/grants/<pkg>`.
pub(super) fn has_perm(vm: &mut Vm) -> bool {
    let pkg = vm.ext.fw.pkg.clone();
    if pkg.is_empty() { return false; }
    if pkg == "android" { return true; }
    let path = format!("/data/system/grants/{pkg}");
    vm.ext.files.slurp(&path).is_some_and(|b| String::from_utf8_lossy(&b).lines().any(|l| l.trim() == "android.permission.CAMERA"))
}

pub(super) fn cameras(vm: &mut Vm) -> Vec<CamInfo> {
    if !enabled(vm) { return vec![]; }
    vm.host.cameras()
}

pub(super) fn busy(vm: &Vm) -> bool {
    vm.ext.fw.camera.active.is_some() || vm.ext.fw.camera.modern.is_some()
}

fn session_mut(vm: &mut Vm, h: i64) -> Option<&mut Session> {
    let state = &mut vm.ext.fw.camera;
    if h == 0 || h != state.next_device { return None; }
    state.active.as_mut()
}

fn post(vm: &mut Vm, weak: u32, looper: u32, what: i32, arg1: i32, arg2: i32, obj: u32) {
    if weak == 0 || looper == 0 || looper as usize >= vm.ext.fw.loopers.len() { return; }
    let g = vm.globals[weak as usize];
    if g == 0 { return; }
    let g2 = vm.global(g);
    let obj_g = if obj == 0 { 0 } else { vm.global(obj) };
    let cb = if obj_g == 0 {
        Cb::Call(g2, "Landroid/hardware/Camera;", "postEventFromNative(Ljava/lang/Object;IIILjava/lang/Object;)V", vec![what as u32, arg1 as u32, arg2 as u32, 0])
    } else {
        Cb::CallObj(g2, "Landroid/hardware/Camera;", "postEventFromNative(Ljava/lang/Object;IIILjava/lang/Object;)V", vec![what as u32, arg1 as u32, arg2 as u32], obj_g)
    };
    vm.ext.fw.loopers[looper as usize].cbs.push_back(cb);
    wake_looper(vm, looper);
}

fn parse_size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    if w >= 16 && h >= 16 && w <= 8192 && h <= 8192 && w & 1 == 0 && h & 1 == 0 { Some((w, h)) } else { None }
}

fn format_sizes(sizes: &[(u32, u32)]) -> String {
    sizes.iter().map(|(w, h)| format!("{w}x{h}")).collect::<Vec<_>>().join(",")
}

fn serialize_params(info: &CamInfo, preview: (u32, u32), picture: (u32, u32), fps: u32, quality: i32, rotation: i32, focus: &str) -> String {
    let sizes = info.supported_sizes();
    let size_list = format_sizes(&sizes);
    let max_fps = info.capped_fps();
    let min_fps = max_fps.min(15);
    let focus_vals = if info.autofocus { "auto,fixed" } else { "fixed" };
    let fps_list = if max_fps <= 15 { format!("{max_fps}") } else { format!("15,{max_fps}") };
    [
        format!("auto-exposure-lock=false"),
        format!("auto-exposure-lock-supported=false"),
        format!("auto-whitebalance-lock=false"),
        format!("auto-whitebalance-lock-supported=false"),
        format!("exposure-compensation=0"),
        format!("exposure-compensation-step=0.0"),
        format!("flash-mode=off"),
        format!("flash-mode-values=off"),
        format!("focus-mode={}", focus),
        format!("focus-mode-values={focus_vals}"),
        format!("horizontal-view-angle=60"),
        format!("jpeg-quality={}", quality),
        format!("max-exposure-compensation=0"),
        format!("max-zoom=0"),
        format!("min-exposure-compensation=0"),
        format!("picture-format=jpeg"),
        format!("picture-format-values=jpeg"),
        format!("picture-size={}x{}", picture.0, picture.1),
        format!("picture-size-values={size_list}"),
        format!("preview-format=yuv420sp"),
        format!("preview-format-values=yuv420sp"),
        format!("preview-fps-range={},{}", min_fps * 1000, max_fps * 1000),
        format!("preview-fps-range-values=({},{})", min_fps * 1000, max_fps * 1000),
        format!("preview-frame-rate={}", fps),
        format!("preview-frame-rate-values={fps_list}"),
        format!("preview-size={}x{}", preview.0, preview.1),
        format!("preview-size-values={size_list}"),
        format!("rotation={}", rotation),
        format!("smooth-zoom-supported=false"),
        format!("vertical-view-angle=45"),
        format!("video-frame-format=yuv420sp"),
        format!("video-stabilization=false"),
        format!("video-stabilization-supported=false"),
        format!("whitebalance=auto"),
        format!("whitebalance-values=auto"),
        format!("zoom=0"),
        format!("zoom-supported=false"),
    ].join(";")
}

/// Convert NV21 (Y plane followed by interleaved V, U) into planar YV12 `Frame` for `Bmp::video`.
pub fn nv21_to_frame(nv21: &[u8], w: usize, h: usize) -> Option<Rc<Frame>> {
    let w = w & !1;
    let h = h & !1;
    if w == 0 || h == 0 || nv21.len() < w * h * 3 / 2 { return None; }
    let f = Frame::empty(w, w, h);
    let y_len = w * h;
    let ((u_off, c_st), (v_off, _)) = (f.plane(1), f.plane(2));
    let ptr = f.px.as_ptr() as *mut u8;
    unsafe {
        std::ptr::copy_nonoverlapping(nv21.as_ptr(), ptr, y_len);
        let src_uv = &nv21[y_len..y_len + y_len / 2];
        let mut i = 0;
        for row in 0..h / 2 {
            let dst_row = row * c_st;
            for col in 0..w / 2 {
                *ptr.add(v_off + dst_row + col) = src_uv[i];
                *ptr.add(u_off + dst_row + col) = src_uv[i + 1];
                i += 2;
            }
        }
    }
    Some(f)
}

/// Convert an NV21 pixel to packed 0xAABBGGRR (BT.601 limited range) for `gfx::jpeg::encode`.
#[inline]
fn nv21_pixel(nv21: &[u8], w: usize, h: usize, x: usize, y: usize) -> u32 {
    let l = nv21[y * w + x] as i32 - 16;
    let uv = w * h + (y >> 1) * w + (x & !1);
    let v = nv21[uv] as i32 - 128;
    let u = nv21[uv + 1] as i32 - 128;
    let r = ((298 * l + 409 * v + 128) >> 8).clamp(0, 255) as u32;
    let g = ((298 * l - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u32;
    let b = ((298 * l + 516 * u + 128) >> 8).clamp(0, 255) as u32;
    0xff00_0000 | b << 16 | g << 8 | r
}

/// Encode an NV21 frame to baseline JPEG using the built-in `gfx::jpeg` encoder.
pub fn nv21_to_jpeg(nv21: &[u8], w: usize, h: usize, quality: i32, rot: i32) -> Vec<u8> {
    let w = w & !1;
    let h = h & !1;
    if w == 0 || h == 0 || nv21.len() < w * h * 3 / 2 { return vec![]; }
    let q = quality.clamp(1, 100);
    let r = ((rot % 360) + 360) % 360;
    match r {
        90 => crate::gfx::jpeg::encode(h, w, q, &|x, y| nv21_pixel(nv21, w, h, y, h - 1 - x)),
        180 => crate::gfx::jpeg::encode(w, h, q, &|x, y| nv21_pixel(nv21, w, h, w - 1 - x, h - 1 - y)),
        270 => crate::gfx::jpeg::encode(h, w, q, &|x, y| nv21_pixel(nv21, w, h, w - 1 - y, x)),
        _ => crate::gfx::jpeg::encode(w, h, q, &|x, y| nv21_pixel(nv21, w, h, x, y)),
    }
}

fn deliver_picture(vm: &mut Vm) {
    let (msg, weak, looper, w, h, q, rot, jpeg) = {
        let Some(s) = vm.ext.fw.camera.active.as_mut() else { return };
        if s.take_pending == 0 || !s.has_frame { return; }
        let msg = std::mem::take(&mut s.take_pending);
        let jpeg = if msg & CAMERA_MSG_COMPRESSED_IMAGE != 0 { nv21_to_jpeg(&s.nv21, s.frame_w as usize, s.frame_h as usize, s.jpeg_quality, s.rotation) } else { vec![] };
        (msg, s.weak, s.looper, s.frame_w, s.frame_h, s.jpeg_quality, s.rotation, jpeg)
    };
    let _ = (w, h, q, rot);
    if msg & CAMERA_MSG_SHUTTER != 0 { post(vm, weak, looper, CAMERA_MSG_SHUTTER, 0, 0, 0); }
    if msg & CAMERA_MSG_COMPRESSED_IMAGE != 0 && !jpeg.is_empty() {
        let arr = vm.arr_bytes(&jpeg);
        post(vm, weak, looper, CAMERA_MSG_COMPRESSED_IMAGE, 0, 0, arr);
    }
}

// Camera1 clients may stop preview before handing the camera to MediaRecorder.
fn accepts_video(s: &Session, w: u32, h: u32, fps: u32) -> bool {
    (1..=s.info.capped_fps()).contains(&fps) &&
        ((s.preview_w, s.preview_h) == (w, h) || (!s.previewing && s.info.sizes.contains(&(w, h))))
}

pub(super) fn ready(vm: &mut Vm, id: u64, w: u32, h: u32, fps: u32) -> bool {
    let Some(s) = session_mut(vm, id as i64) else { return false };
    if !accepts_video(s, w, h, fps) { return false; }
    if (s.preview_w, s.preview_h) == (w, h) { return true; }
    let old = (s.preview_w, s.preview_h, s.fps);
    (s.preview_w, s.preview_h, s.fps) = (w, h, fps);
    if reopen(vm).is_ok() && session_mut(vm, id as i64).is_some_and(|s| (s.preview_w, s.preview_h) == (w, h)) { return true; }
    if let Some(s) = session_mut(vm, id as i64) { (s.preview_w, s.preview_h, s.fps) = old; }
    if reopen(vm).is_err() { vm.log(5, "camera", "Could not restore preview format"); }
    false
}

pub(super) fn start_preview(vm: &mut Vm, h: i64) -> NRes {
    if !has_perm(vm) { return err("Ljava/lang/RuntimeException;", "Fail to connect to camera service"); }
    let host_id = { let Some(s) = session_mut(vm, h) else { return err("Ljava/lang/RuntimeException;", "Camera is released") }; if s.previewing { return Ok(0); } s.host_id };
    if let Err(e) = vm.host.cam_start(host_id) { return err("Ljava/lang/RuntimeException;", &format!("startPreview failed: {e}")); }
    if let Some(s) = session_mut(vm, h) { s.previewing = true; }
    Ok(0)
}

/// Stop and release any active host camera immediately (app pause/stop/shutdown/revocation).
pub fn stop_all(vm: &mut Vm) {
    super::camera_device::stop(vm);
    if super::recorder::using_video(vm) { super::recorder::end(vm, true); }
    let Some(s) = vm.ext.fw.camera.active.take() else { return };
    if s.previewing { vm.host.cam_stop(s.host_id); }
    vm.host.cam_close(s.host_id);
    if s.weak != 0 { vm.drop_global(s.weak); }
    for g in s.bufs { vm.drop_global(g); }
}

/// Non-blocking poll called from `Machine::step_`. Returns `u64::MAX` when idle.
pub fn tick(vm: &mut Vm) -> u64 {
    let Some(active) = vm.ext.fw.camera.active.as_ref() else { return u64::MAX };
    if !active.previewing && !active.focus_pending && active.take_pending == 0 { return u64::MAX; }

    // Immediately stop and notify if permission or global opt-in was revoked mid-session.
    if !enabled(vm) || !has_perm(vm) {
        let (weak, looper) = { let s = vm.ext.fw.camera.active.as_ref().unwrap(); (s.weak, s.looper) };
        post(vm, weak, looper, CAMERA_MSG_ERROR, CAMERA_ERROR_EVICTED, 0, 0);
        stop_all(vm);
        return u64::MAX;
    }

    if vm.ext.fw.camera.active.as_ref().is_some_and(|s| s.focus_pending) {
        let (weak, looper) = { let s = vm.ext.fw.camera.active.as_mut().unwrap(); s.focus_pending = false; (s.weak, s.looper) };
        post(vm, weak, looper, CAMERA_MSG_FOCUS, 1, 0, 0);
    }

    if vm.ext.fw.camera.active.as_ref().is_some_and(|s| s.take_pending != 0 && s.has_frame) {
        deliver_picture(vm);
    }

    let previewing = vm.ext.fw.camera.active.as_ref().is_some_and(|s| s.previewing);
    if !previewing { return u64::MAX; }

    let (host_id, fps) = { let s = vm.ext.fw.camera.active.as_ref().unwrap(); (s.host_id, s.fps.clamp(1, MAX_FPS)) };
    let mut buf = { std::mem::take(&mut vm.ext.fw.camera.active.as_mut().unwrap().nv21) };
    super::recorder::tick(vm);
    let res = vm.host.cam_pull(host_id, &mut buf);
    if let Ok(Some((w, h, _))) = res { super::recorder::frame(vm, &buf, w, h); }
    if let Some(s) = vm.ext.fw.camera.active.as_mut() { s.nv21 = buf; }

    match res {
        Ok(Some((w, h, pts))) => {
            let (surf, turn, cb_on, with_buffer, weak, looper, need_pic, nv21_len) = {
                let s = vm.ext.fw.camera.active.as_mut().unwrap();
                s.frame_w = w; s.frame_h = h; s.frame_pts = pts; s.has_frame = true;
                (s.surf.clone(), ((s.display_rot / 90) & 3) as u8, s.cb_on, s.with_buffer, s.weak, s.looper, s.take_pending != 0, s.nv21.len())
            };
            if let Some(surf) = surf {
                let f = { let s = vm.ext.fw.camera.active.as_ref().unwrap(); nv21_to_frame(&s.nv21, w as usize, h as usize) };
                if let Some(f) = f {
                    let bmp = Rc::new(Bmp::video(f.shot().turned(turn)));
                    queue_at(vm, &surf, bmp, pts);
                }
            }
            if cb_on && nv21_len >= (w as usize) * (h as usize) * 3 / 2 {
                if with_buffer {
                    let g = vm.ext.fw.camera.active.as_mut().unwrap().bufs.pop_front();
                    if let Some(g) = g {
                        let arr = vm.globals[g as usize];
                        if arr != 0 {
                            let dst = vm.heap.bytes(arr);
                            let copy_len = dst.len().min(nv21_len);
                            if dst.len() >= (w as usize) * (h as usize) * 3 / 2 {
                                dst[..copy_len].copy_from_slice(&vm.ext.fw.camera.active.as_ref().unwrap().nv21[..copy_len]);
                                post(vm, weak, looper, CAMERA_MSG_PREVIEW_FRAME, 0, 0, arr);
                            }
                        }
                        vm.drop_global(g);
                    }
                } else {
                    let need = (w as usize) * (h as usize) * 3 / 2;
                    let buf = std::mem::take(&mut vm.ext.fw.camera.active.as_mut().unwrap().nv21);
                    let arr = vm.arr_bytes(&buf[..need]);
                    if let Some(s) = vm.ext.fw.camera.active.as_mut() { s.nv21 = buf; }
                    post(vm, weak, looper, CAMERA_MSG_PREVIEW_FRAME, 0, 0, arr);
                }
            }
            if need_pic { deliver_picture(vm); }
        }
        Ok(None) => {}
        Err(msg) => {
            vm.log(5, "camera", &format!("capture error: {msg}"));
            let (weak, looper) = { let s = vm.ext.fw.camera.active.as_ref().unwrap(); (s.weak, s.looper) };
            let code = if msg.contains("disconnect") || msg.contains("lost") { CAMERA_ERROR_SERVER_DIED } else { CAMERA_ERROR_UNKNOWN };
            post(vm, weak, looper, CAMERA_MSG_ERROR, code, 0, 0);
            stop_all(vm);
            return u64::MAX;
        }
    }
    (1_000_000_000u64 / fps as u64).clamp(16_000_000, 66_000_000)
}

fn reopen(vm: &mut Vm) -> Result<(), String> {
    let (host_id, w, h, fps, was_previewing) = {
        let s = vm.ext.fw.camera.active.as_mut().ok_or("released")?;
        let was = s.previewing;
        s.previewing = false;
        s.has_frame = false;
        (s.host_id, s.preview_w, s.preview_h, s.fps, was)
    };
    if was_previewing { vm.host.cam_stop(host_id); }
    vm.host.cam_close(host_id);
    let (nw, nh, nf) = vm.host.cam_open(host_id, w, h, fps)?;
    if was_previewing { vm.host.cam_start(host_id)?; }
    if let Some(s) = vm.ext.fw.camera.active.as_mut() {
        (s.preview_w, s.preview_h, s.fps, s.previewing) = (nw, nh, nf.clamp(1, MAX_FPS), was_previewing);
    }
    Ok(())
}

pub fn register(n: &mut Nats) {
    n.class("Ltinydroid/Cameras;");
    n.n("legacyParameters", |vm, a| {
        let list = cameras(vm);
        let Some(info) = list.get(a.i(0) as usize) else { return Ok(0) };
        let size = info.preferred_size();
        let focus = if info.autofocus { "auto" } else { "fixed" };
        let params = serialize_params(info, size, size, info.capped_fps(), 90, 0, focus);
        Ok(vm.str_new(&params) as u64)
    });

    n.class("Landroid/hardware/Camera;");
    n.n("getNumberOfCameras", |vm, _| Ok(cameras(vm).len() as u64));
    n.n("_getCameraInfo", |vm, a| {
        let list = cameras(vm);
        let Some(info) = list.get(a.i(0) as usize) else { return err("Ljava/lang/RuntimeException;", "Fail to get camera info"); };
        let o = a.r(1);
        vm.set_field(o, "facing", if info.front { CAMERA_FACING_FRONT } else { CAMERA_FACING_BACK } as u64);
        vm.set_field(o, "orientation", info.orientation as u64);
        vm.set_field(o, "canDisableShutterSound", 1);
        Ok(0)
    });
    n.n("native_setup", |vm, a| {
        if !enabled(vm) { return Ok(ENODEV as u32 as u64); }
        if !has_perm(vm) { return Ok(EACCES as u32 as u64); }
        if busy(vm) { return Ok(EBUSY as u32 as u64); }
        let list = cameras(vm);
        let Some(info) = list.get(a.i(2) as usize).cloned() else { return Ok(ENODEV as u32 as u64); };
        let (pw, ph) = info.preferred_size();
        let req_fps = info.capped_fps();
        let (w, h, fps) = match vm.host.cam_open(info.id, pw, ph, req_fps) {
            Ok(v) => v,
            Err(e) => {
                vm.log(5, "camera", &format!("open failed: {e}"));
                let code = if e.contains("denied") || e.contains("permission") { EACCES } else if e.contains("busy") { EBUSY } else { ENODEV };
                return Ok(code as u32 as u64);
            }
        };
        let weak = vm.global(a.r(1));
        let looper = { let l = super::os::looper_of(vm); if l != 0 { l } else { vm.ext.fw.main_looper } };
        let focus_mode = if info.autofocus { "auto" } else { "fixed" }.into();
        vm.ext.fw.camera.next_device += 1;
        let token = vm.ext.fw.camera.next_device;
        let host_id = info.id;
        vm.ext.fw.camera.active = Some(Session {
            host_id, info, weak, looper, preview_w: w, preview_h: h, picture_w: w, picture_h: h,
            fps: fps.clamp(1, MAX_FPS), jpeg_quality: 90, rotation: 0, display_rot: 0, focus_mode,
            previewing: false, cb_on: false, with_buffer: false, bufs: VecDeque::new(), surf: None,
            take_pending: 0, nv21: Vec::new(), frame_w: 0, frame_h: 0, frame_pts: 0, has_frame: false, focus_pending: false,
        });
        vm.set_field(a.r(0), "mNativeContext", token as u64);
        Ok(0)
    });
    n.n("native_release", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        if h != 0 {
            vm.set_field(a.r(0), "mNativeContext", 0);
            if session_mut(vm, h).is_some() { stop_all(vm); }
        }
        Ok(0)
    });
    n.n("native_getParameters", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        let Some(s) = session_mut(vm, h) else { return err("Ljava/lang/RuntimeException;", "getParameters failed (empty parameters)"); };
        let p = serialize_params(&s.info, (s.preview_w, s.preview_h), (s.picture_w, s.picture_h), s.fps, s.jpeg_quality, s.rotation, &s.focus_mode);
        Ok(vm.str_new(&p) as u64)
    });
    n.n("native_setParameters", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        let raw = vm.str_get(a.r(1));
        let need_reopen = {
            let Some(s) = session_mut(vm, h) else { return err("Ljava/lang/RuntimeException;", "setParameters failed") };
            let (old_w, old_h, old_fps) = (s.preview_w, s.preview_h, s.fps);
            let supported = s.info.supported_sizes();
            let max_fps = s.info.capped_fps();
            for pair in raw.split(';') {
                let Some((k, v)) = pair.split_once('=') else { continue };
                match k {
                    "preview-size" => if let Some((w, h)) = parse_size(v) { if supported.contains(&(w, h)) { (s.preview_w, s.preview_h) = (w, h); } }
                    "picture-size" => if let Some((w, h)) = parse_size(v) { if supported.contains(&(w, h)) { (s.picture_w, s.picture_h) = (w, h); } }
                    "preview-frame-rate" => if let Ok(f) = v.parse::<u32>() { s.fps = f.clamp(1, max_fps); }
                    "preview-fps-range" => if let Some((_, hi)) = v.split_once(',') { if let Ok(f) = hi.parse::<u32>() { s.fps = (f / 1000).max(1).min(max_fps); } }
                    "jpeg-quality" => if let Ok(q) = v.parse::<i32>() { s.jpeg_quality = q.clamp(1, 100); }
                    "rotation" => if let Ok(r) = v.parse::<i32>() { s.rotation = ((r % 360) + 360) % 360; }
                    "focus-mode" => if v == "fixed" || (v == "auto" && s.info.autofocus) { s.focus_mode = v.into(); }
                    _ => {}
                }
            }
            (old_w, old_h, old_fps) != (s.preview_w, s.preview_h, s.fps)
        };
        if need_reopen { if let Err(e) = reopen(vm) { return err("Ljava/lang/RuntimeException;", &format!("setParameters failed: {e}")); } }
        Ok(0)
    });
    n.n("setPreviewSurface", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        let surf_h = if a.r(1) == 0 { 0 } else { native_of(vm, a.r(1), "mNativeObject") };
        let surf = if surf_h == 0 { None } else { Some(sf_of(surf_h).clone()) };
        if let Some(s) = session_mut(vm, h) { s.surf = surf; }
        Ok(0)
    });
    n.n("setPreviewTexture", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        let surf_h = if a.r(1) == 0 { 0 } else { native_of(vm, a.r(1), "mSurfaceTexture") };
        let surf = if surf_h == 0 { None } else { Some(sf_of(surf_h).clone()) };
        if let Some(s) = session_mut(vm, h) { s.surf = surf; }
        Ok(0)
    });
    n.n("startPreview", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        start_preview(vm, h)
    });
    n.n("_stopPreview", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        let host_id = { let Some(s) = session_mut(vm, h) else { return Ok(0) }; if !s.previewing { return Ok(0); } s.previewing = false; s.has_frame = false; s.host_id };
        if super::recorder::using_video(vm) { super::recorder::end(vm, true); }
        vm.host.cam_stop(host_id);
        Ok(0)
    });
    n.n("previewEnabled", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        Ok(session_mut(vm, h).is_some_and(|s| s.previewing) as u64)
    });
    n.n("setHasPreviewCallback", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        if let Some(s) = session_mut(vm, h) {
            s.cb_on = a.z(1);
            s.with_buffer = a.z(2);
            if !s.cb_on || !s.with_buffer {
                let old: Vec<_> = s.bufs.drain(..).collect();
                for g in old { vm.drop_global(g); }
            }
        }
        Ok(0)
    });
    n.n("_addCallbackBuffer", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        if a.r(1) == 0 || a.i(2) != CAMERA_MSG_PREVIEW_FRAME { return Ok(0); }
        let g = vm.global(a.r(1));
        if let Some(s) = session_mut(vm, h) {
            if s.bufs.len() < 8 { s.bufs.push_back(g); } else { vm.drop_global(g); }
        } else {
            vm.drop_global(g);
        }
        Ok(0)
    });
    n.n("native_autoFocus", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        if let Some(s) = session_mut(vm, h) { s.focus_pending = true; }
        Ok(0)
    });
    n.n("native_cancelAutoFocus", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        if let Some(s) = session_mut(vm, h) { s.focus_pending = false; }
        Ok(0)
    });
    n.n("native_takePicture", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        let msg = a.i(1);
        let ready = if let Some(s) = session_mut(vm, h) { s.take_pending = msg; s.has_frame } else { return err("Ljava/lang/RuntimeException;", "takePicture failed"); };
        if ready { deliver_picture(vm); }
        Ok(0)
    });
    n.n("setDisplayOrientation", |vm, a| {
        let h = vm.get_field(a.r(0), "mNativeContext") as i64;
        if let Some(s) = session_mut(vm, h) { s.display_rot = ((a.i(1) % 360) + 360) % 360; }
        Ok(0)
    });
    n.n("_enableShutterSound", |_, _| Ok(1));
    for s in ["lock", "unlock", "reconnect", "_startFaceDetection", "_stopFaceDetection", "enableFocusMoveCallback", "setPreviewCallbackSurface", "getAudioRestriction", "setAudioRestriction", "startSmoothZoom", "stopSmoothZoom"] {
        n.n(s, |_, _| Ok(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_nv21(w: usize, h: usize, frame_no: u8) -> Vec<u8> {
        let mut b = vec![0u8; w * h * 3 / 2];
        for y in 0..h {
            for x in 0..w {
                b[y * w + x] = ((x + y + frame_no as usize * 8) & 0xff) as u8;
            }
        }
        let uv = &mut b[w * h..];
        for i in (0..uv.len()).step_by(2) {
            uv[i] = 160;     // V
            uv[i + 1] = 100; // U
        }
        b
    }

    #[test]
    fn nv21_converts_to_yv12_frame() {
        let nv21 = synthetic_nv21(64, 48, 1);
        let f = nv21_to_frame(&nv21, 64, 48).expect("valid frame");
        assert_eq!(f.w, 64);
        assert_eq!(f.h, 48);
        assert!(f.vu);
        assert_eq!(f.px[0], nv21[0]);
        let (u_off, _) = f.plane(1);
        let (v_off, _) = f.plane(2);
        assert_eq!(f.px[v_off], 160);
        assert_eq!(f.px[u_off], 100);
    }

    #[test]
    fn nv21_encodes_valid_jpeg_all_rotations() {
        let nv21 = synthetic_nv21(64, 48, 2);
        for rot in [0, 90, 180, 270] {
            let jpg = nv21_to_jpeg(&nv21, 64, 48, 85, rot);
            assert!(jpg.len() > 200, "rotation {rot} produced empty jpeg");
            assert_eq!(&jpg[..2], &[0xff, 0xd8], "missing JPEG SOI");
            assert_eq!(&jpg[jpg.len() - 2..], &[0xff, 0xd9], "missing JPEG EOI");
        }
    }

    fn synthetic_session() -> Session {
        let info = CamInfo { id: 0, name: "Synthetic".into(), front: true, orientation: 270, sizes: vec![(640, 480), (1280, 720)], max_fps: 60, autofocus: false };
        assert_eq!(info.capped_fps(), 30);
        Session {
            host_id: 0, info, weak: 0, looper: 0, preview_w: 640, preview_h: 480, picture_w: 640, picture_h: 480,
            fps: 30, jpeg_quality: 90, rotation: 0, display_rot: 0, focus_mode: "fixed".into(),
            previewing: false, cb_on: false, with_buffer: false, bufs: VecDeque::new(), surf: None,
            take_pending: 0, nv21: vec![], frame_w: 0, frame_h: 0, frame_pts: 0, has_frame: false, focus_pending: false,
        }
    }

    #[test]
    fn revoked_session_reports_error_and_cannot_control_reopened_camera() {
        struct Fake;
        impl Host for Fake {
            fn now(&self) -> u64 { 0 }
            fn wall_ms(&self) -> i64 { 0 }
            fn log(&mut self, _: i32, _: &str, _: &str) {}
            fn random(&mut self, b: &mut [u8]) { b.fill(0); }
        }
        let mut vm = Vm::new(Box::new(Fake));
        let mut s = synthetic_session();
        s.previewing = true;
        s.weak = vm.global(42);
        vm.ext.fw.loopers.resize_with(2, Default::default);
        s.looper = 1;
        vm.ext.fw.camera.next_device = 1;
        vm.ext.fw.camera.active = Some(s);
        tick(&mut vm);
        assert!(!busy(&vm));
        let Some(Cb::Call(g, _, _, args)) = vm.ext.fw.loopers[1].cbs.pop_front() else { panic!("missing error") };
        assert_eq!(vm.globals[g as usize], 42);
        assert_eq!(args[1], CAMERA_ERROR_EVICTED as u32);
        vm.ext.fw.camera.next_device += 1;
        vm.ext.fw.camera.active = Some(synthetic_session());
        assert!(session_mut(&mut vm, 1).is_none());
        assert!(session_mut(&mut vm, 2).is_some());
    }

    #[test]
    fn params_only_expose_supported_features() {
        let s = synthetic_session();
        assert!(!s.previewing);
        assert!(accepts_video(&s, 640, 480, 30));
        assert!(accepts_video(&s, 1280, 720, 30));
        assert!(!accepts_video(&s, 1920, 1080, 30));
        assert!(!accepts_video(&s, 640, 480, 31));
        let p = serialize_params(&s.info, (s.preview_w, s.preview_h), (s.picture_w, s.picture_h), s.fps, s.jpeg_quality, s.rotation, &s.focus_mode);
        assert!(p.contains("focus-mode-values=fixed;"));
        assert!(!p.contains("focus-mode-values=auto"));
        assert!(p.contains("flash-mode-values=off;"));
        assert!(p.contains("preview-size-values=640x480,1280x720;"));
        assert!(p.contains("preview-fps-range-values=(15000,30000);"));
        assert!(p.contains("exposure-compensation-step=0.0;"));
        assert!(p.contains("min-exposure-compensation=0;"));
        assert!(p.contains("max-exposure-compensation=0;"));
        assert!(p.contains("video-stabilization-supported=false;"));
    }

    #[test]
    fn odd_or_short_nv21_rejected_safely() {
        assert!(nv21_to_frame(&[0; 10], 64, 48).is_none());
        assert!(nv21_to_frame(&[], 0, 0).is_none());
        assert!(nv21_to_jpeg(&[0; 10], 64, 48, 80, 0).is_empty());
    }
}
