use super::camera_tags::SECTIONS;
use crate::heap::Ref;
use crate::natives::lang::err;
use crate::vm::*;
use std::collections::BTreeMap;

type Entries = BTreeMap<u32, Vec<u8>>;
const ARG: &str = "Ljava/lang/IllegalArgumentException;";
const CLOSED: &str = "Ljava/lang/IllegalStateException;";

#[derive(Default)]
pub(super) struct Metadata {
    next: i64,
    objects: BTreeMap<i64, Entries>,
}

impl Metadata {
    fn insert(&mut self, entries: Entries) -> u64 {
        self.next += 1;
        self.objects.insert(self.next, entries);
        self.next as u64
    }

    fn get(&self, id: i64) -> Result<&Entries, Trap> {
        self.objects.get(&id).ok_or_else(|| Trap::New(CLOSED, "Camera metadata is closed".into()))
    }
}

fn tag(name: &str) -> Option<u32> {
    SECTIONS.iter().enumerate().find_map(|(section, (prefix, entries))| {
        let key = name.strip_prefix(prefix)?.strip_prefix('.')?;
        entries.iter().position(|(entry, _)| *entry == key).map(|entry| ((section as u32) << 16) | entry as u32)
    })
}

fn kind(tag: u32) -> Option<u8> {
    Some(SECTIONS.get((tag >> 16) as usize)?.1.get((tag & 0xffff) as usize)?.1)
}

fn get_tag(vm: &Vm, name: Ref) -> NRes {
    if name != 0 { if let Some(tag) = tag(&vm.str_get(name)) { return Ok(tag as u64); } }
    err(ARG, "Unknown camera metadata key")
}

fn get_type(tag: u32) -> NRes {
    match kind(tag) { Some(kind) => Ok(kind as u64), None => err(ARG, "Unknown camera metadata tag") }
}

pub(super) fn register(n: &mut Nats) {
    n.class("Landroid/hardware/camera2/impl/CameraMetadataNative;");
    n.n("nativeAllocate", |vm, _| Ok(vm.ext.fw.camera_metadata.insert(Entries::new())));
    n.n("nativeAllocateCopy", |vm, a| {
        let entries = vm.ext.fw.camera_metadata.get(a.j(0))?.clone();
        Ok(vm.ext.fw.camera_metadata.insert(entries))
    });
    n.n("nativeClose", |vm, a| { vm.ext.fw.camera_metadata.objects.remove(&a.j(0)); Ok(0) });
    n.n("nativeSwap", |vm, a| {
        let m = &mut vm.ext.fw.camera_metadata;
        let (first, second) = (a.j(0), a.j(2));
        m.get(first)?;
        m.get(second)?;
        if first != second {
            let old = m.objects.remove(&first).unwrap();
            let other = m.objects.insert(second, old).unwrap();
            m.objects.insert(first, other);
        }
        Ok(0)
    });
    n.n("nativeGetEntryCount", |vm, a| Ok(vm.ext.fw.camera_metadata.get(a.j(0))?.len() as u64));
    n.n("nativeIsEmpty", |vm, a| Ok(vm.ext.fw.camera_metadata.get(a.j(0))?.is_empty() as u64));
    n.n("nativeGetTagFromKey", |vm, a| get_tag(vm, a.r(0)));
    n.n("nativeGetTagFromKeyLocal", |vm, a| get_tag(vm, a.r(2)));
    n.n("nativeGetTypeFromTag", |_, a| get_type(a.u(0)));
    n.n("nativeGetTypeFromTagLocal", |_, a| get_type(a.u(2)));
    n.n("nativeReadValues", |vm, a| {
        let bytes = vm.ext.fw.camera_metadata.get(a.j(1))?.get(&a.u(0)).cloned();
        Ok(bytes.as_ref().map_or(0, |bytes| vm.arr_bytes(bytes) as u64))
    });
    n.n("nativeWriteValues", |vm, a| {
        let tag = a.u(0);
        let id = a.j(2);
        let Some(kind) = kind(tag) else { return err(ARG, "Unknown camera metadata tag") };
        let bytes = if a.r(1) == 0 { None } else { Some(vm.heap.bytes(a.r(1))) };
        let width = [1, 4, 4, 8, 8, 8][kind as usize];
        if bytes.as_ref().is_some_and(|b| b.len() % width != 0) { return err(ARG, "Invalid camera metadata value length"); }
        let Some(entries) = vm.ext.fw.camera_metadata.objects.get_mut(&id) else { return err(CLOSED, "Camera metadata is closed") };
        if let Some(bytes) = bytes { entries.insert(tag, bytes.to_vec()); } else { entries.remove(&tag); }
        Ok(0)
    });
    n.n("nativeSetupGlobalVendorTagDescriptor", |_, _| Ok(0));
    n.n("nativeGetAllVendorKeys", |_, _| Ok(0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_11_camera_metadata_tags() {
        assert_eq!(tag("android.control.aeAvailableTargetFpsRanges"), Some(0x1_0014));
        assert_eq!(kind(tag("android.sensor.timestamp").unwrap()), Some(3));
        assert_eq!(kind(tag("android.lens.facing").unwrap()), Some(0));
        assert_eq!(tag("android.lens.info.vendor"), None);
        assert_eq!(kind(u32::MAX), None);
    }
}
