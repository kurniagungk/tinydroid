use super::camera::{self, nv21_to_frame, nv21_to_jpeg};
use super::hard::{JPEG, PRIVATE, YUV};
use super::view::{native_of, queue_at, queue_jpeg, sf_of, SurfRc};
use crate::gfx::paint::Bmp;
use crate::heap::Ref;
use crate::natives::lang::err;
use crate::vm::*;
use std::rc::Rc;

pub(super) struct Device {
    token: i64,
    host: u32,
    started: bool,
    nv21: Vec<u8>,
    scaled: Vec<u8>,
    stamp: i64,
    clock_offset: Option<i128>,
}

/// Align host camera timestamps (e.g. macOS uptime from AVFoundation) to the VM monotonic clock
/// so video and audio tracks share one epoch in MediaMuxer while preserving frame spacing.
fn sync_stamp(host_stamp: i64, vm_now: u64, prev: i64, offset: &mut Option<i128>) -> i64 {
    let base = *offset.get_or_insert_with(|| vm_now as i128 - host_stamp as i128);
    let aligned = (host_stamp as i128 + base).clamp(1, i64::MAX as i128) as i64;
    aligned.max(prev.saturating_add(1))
}

pub(super) fn stop(vm: &mut Vm) {
    if let Some(device) = vm.ext.fw.camera.modern.take() {
        if device.started { vm.host.cam_stop(device.host); }
        vm.host.cam_close(device.host);
    }
}

fn surface(vm: &Vm, object: Ref) -> Option<SurfRc> {
    let handle = native_of(vm, object, "mNativeObject");
    if handle == 0 { return None; }
    let s = sf_of(handle);
    if s.borrow().dead { return None; }
    Some(s.clone())
}

fn format(s: &super::view::Surf) -> i32 { s.line.as_ref().map_or(PRIVATE, |line| line.format()) }

fn resize(source: &[u8], (w, h): (usize, usize), (ow, oh): (usize, usize), out: &mut Vec<u8>) {
    out.resize(ow * oh * 3 / 2, 0);
    for y in 0..oh {
        for x in 0..ow { out[y * ow + x] = source[(y * h / oh) * w + x * w / ow]; }
    }
    for y in 0..oh / 2 {
        for x in 0..ow / 2 {
            let a = w * h + (y * h / oh) * w + (x * w / ow) * 2;
            let b = ow * oh + y * ow + x * 2;
            out[b..b + 2].copy_from_slice(&source[a..a + 2]);
        }
    }
}

fn pull(vm: &mut Vm, token: i64, targets: Ref, quality: i32, rotation: i32) -> i64 {
    if !vm.ext.fw.camera.modern.as_ref().is_some_and(|d| d.token == token && d.started) { return -1; }
    if !camera::enabled(vm) || !camera::has_perm(vm) { stop(vm); return -2; }
    for index in 0..vm.heap.len(targets) {
        let Some(s) = surface(vm, vm.heap.aget(targets, index)) else { return -1 };
        if s.borrow().line.as_ref().is_some_and(|line| line.full(vm.host.now())) { return 0; }
    }
    let mut d = vm.ext.fw.camera.modern.take().unwrap();
    debug_assert!(d.started);
    let result = vm.host.cam_pull(d.host, &mut d.nv21);
    let (width, height, stamp) = match result {
        Ok(Some(frame)) => frame,
        Ok(None) => { vm.ext.fw.camera.modern = Some(d); return 0; }
        Err(e) => {
            vm.log(5, "camera", &format!("capture error: {e}"));
            vm.ext.fw.camera.modern = Some(d);
            stop(vm);
            return -1;
        }
    };
    let (w, h) = (width as usize, height as usize);
    if w < 2 || h < 2 || (w | h) & 1 != 0 || d.nv21.len() < w * h * 3 / 2 {
        vm.ext.fw.camera.modern = Some(d);
        return 0;
    }
    d.stamp = sync_stamp(stamp, vm.host.now(), d.stamp, &mut d.clock_offset);
    let mut frames = Vec::new();
    let mut live = false;
    let mut delivered = false;
    for index in 0..vm.heap.len(targets) {
        let target = vm.heap.aget(targets, index);
        let Some(s) = surface(vm, target) else { continue };
        live = true;
        let (ow, oh, fmt) = {
            let s = s.borrow();
            (s.w as usize, s.h as usize, format(&s))
        };
        if ow < 2 || oh < 2 || ow > 8192 || oh > 8192 || (ow | oh) & 1 != 0 { continue; }
        if fmt == JPEG {
            let pixels = if (w, h) == (ow, oh) { &d.nv21 } else { resize(&d.nv21, (w, h), (ow, oh), &mut d.scaled); &d.scaled };
            let data = nv21_to_jpeg(pixels, ow, oh, quality, rotation);
            if data.is_empty() { continue; }
            let (jw, jh) = if rotation == 90 || rotation == 270 { (oh, ow) } else { (ow, oh) };
            queue_jpeg(vm, &s, data, jw as i32, jh as i32, d.stamp);
            delivered = true;
            continue;
        }
        if !matches!(fmt, PRIVATE | YUV) { continue; }
        let idx = frames.iter().position(|(sw, sh, _)| (*sw, *sh) == (ow, oh));
        let bmp = if let Some(idx) = idx { Rc::clone(&frames[idx].2) } else {
            let pixels = if (w, h) == (ow, oh) { &d.nv21 } else { resize(&d.nv21, (w, h), (ow, oh), &mut d.scaled); &d.scaled };
            let Some(frame) = nv21_to_frame(pixels, ow, oh) else { continue };
            let bmp = Rc::new(Bmp::video(frame.shot()));
            frames.push((ow, oh, bmp.clone()));
            bmp
        };
        queue_at(vm, &s, bmp, d.stamp);
        delivered = true;
    }
    let timestamp = d.stamp;
    vm.ext.fw.camera.modern = Some(d);
    if !live { -1 } else if !delivered { 0 } else { timestamp }
}

pub(super) fn register(n: &mut Nats) {
    n.class("Ltinydroid/Cameras;");
    n.n("properties", |vm, a| {
        let list = camera::cameras(vm);
        let Some(info) = list.get(a.i(0) as usize) else { return Ok(0) };
        let mut values = vec![info.front as i32, info.orientation, info.capped_fps() as i32];
        for (w, h) in info.supported_sizes() { values.extend([w as i32, h as i32]); }
        Ok(vm.arr_ints(&values) as u64)
    });
    n.n("isBusy", |vm, _| Ok(camera::busy(vm) as u64));
    n.class("Ltinydroid/CameraDevice;");
    n.n("open", |vm, a| {
        if !camera::enabled(vm) { return Ok((-1i64) as u64); }
        if !camera::has_perm(vm) { return Ok((-2i64) as u64); }
        if camera::busy(vm) { return Ok((-3i64) as u64); }
        let list = camera::cameras(vm);
        let Some(info) = list.get(a.i(0) as usize) else { return Ok((-1i64) as u64) };
        let (w, h) = info.supported_sizes().into_iter().max_by_key(|(w, h)| w * h).unwrap();
        if let Err(e) = vm.host.cam_open(info.id, w, h, info.capped_fps()) {
            vm.log(5, "camera", &format!("open failed: {e}"));
            return Ok(if e.contains("permission") || e.contains("denied") { -2i64 } else { -1i64 } as u64);
        }
        vm.ext.fw.camera.next_device += 1;
        let token = vm.ext.fw.camera.next_device;
        vm.ext.fw.camera.modern = Some(Device { token, host: info.id, started: false, nv21: vec![], scaled: vec![], stamp: 0, clock_offset: None });
        Ok(token as u64)
    });
    n.n("start", |vm, a| {
        if !vm.ext.fw.camera.modern.as_ref().is_some_and(|d| d.token == a.j(0)) { return Ok(0); }
        if !camera::enabled(vm) || !camera::has_perm(vm) { stop(vm); return Ok(0); }
        let Some(d) = vm.ext.fw.camera.modern.as_mut() else { return Ok(0) };
        if !d.started { d.started = vm.host.cam_start(d.host).is_ok(); }
        Ok(d.started as u64)
    });
    n.n("pull", |vm, a| Ok(pull(vm, a.j(0), a.r(2), a.i(3), a.i(4)) as u64));
    n.n("pause", |vm, a| {
        if let Some(d) = vm.ext.fw.camera.modern.as_mut().filter(|d| d.token == a.j(0) && d.started) {
            vm.host.cam_stop(d.host);
            d.started = false;
        }
        Ok(0)
    });
    n.n("close", |vm, a| {
        if vm.ext.fw.camera.modern.as_ref().is_some_and(|d| d.token == a.j(0)) { stop(vm); }
        Ok(0)
    });
    n.n("surfaceInfo", |vm, a| {
        let Some(s) = surface(vm, a.r(0)) else { return Ok(0) };
        let s = s.borrow();
        Ok(vm.arr_ints(&[s.w, s.h, format(&s)]) as u64)
    });
    n.class("Landroid/hardware/camera2/legacy/LegacyCameraDevice;");
    n.n("nativeGetSurfaceId", |vm, a| Ok(surface(vm, a.r(0)).map_or(0, |s| s.borrow().id)));
    n.n("nativeDetectSurfaceType", |vm, a| Ok(surface(vm, a.r(0)).map_or(-19, |s| match format(&s.borrow()) { JPEG => 0x21, fmt => fmt }) as u32 as u64));
    n.n("nativeDetectSurfaceDataspace", |vm, a| Ok(surface(vm, a.r(0)).map_or(-19, |s| if format(&s.borrow()) == JPEG { 0x101 } else { 0 }) as u32 as u64));
    n.n("nativeDetectSurfaceDimens", |vm, a| {
        let Some(s) = surface(vm, a.r(0)) else { return Ok(-19i32 as u32 as u64) };
        let s = s.borrow();
        vm.heap.w32(a.r(1), 8, s.w as u32);
        vm.heap.w32(a.r(1), 12, s.h as u32);
        Ok(0)
    });
    n.n("nativeDetectSurfaceUsageFlags", |vm, a| Ok(surface(vm, a.r(0)).map_or(-19, |s| s.borrow().line.as_ref().map_or(0x100, |_| 3)) as u32 as u64));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_resize_keeps_nv21_chroma_order() {
        let mut out = vec![];
        resize(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 20, 30, 21, 31, 22, 32, 23, 33], (4, 4), (2, 2), &mut out);
        assert_eq!(out, [0, 2, 8, 10, 20, 30]);
    }

    #[test]
    fn sync_stamp_rebases_host_uptime_and_keeps_spacing() {
        let mut offset = None;
        let t1 = sync_stamp(81_726_338_000_000, 20_000_000_000, 0, &mut offset);
        let t2 = sync_stamp(81_726_371_000_000, 20_040_000_000, t1, &mut offset);
        let t3 = sync_stamp(81_726_371_000_000, 20_050_000_000, t2, &mut offset);
        assert_eq!(t1, 20_000_000_000);
        assert_eq!(t2, 20_033_000_000);
        assert_eq!(t3, 20_033_000_001);
    }
}
