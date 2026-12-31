//! The bell on macOS: one descriptor that tells when something has happened to any socket of the apps (unix/bell.rs).
use super::sock::{door, Sock};
use std::sync::atomic::*;
static BELL: AtomicI32 = AtomicI32::new(-1);
pub fn bell() -> i32 { BELL.load(Ordering::Relaxed) }
fn event(q: i32, id: usize, filter: i16, flags: u16, fflags: u32) { let e = libc::kevent { ident: id, filter, flags, fflags, data: 0, udata: std::ptr::null_mut() }; unsafe { libc::kevent(q, &e, 1, std::ptr::null_mut(), 0, std::ptr::null()); } }
pub fn hang() { BELL.store(Alarm::new().0, Ordering::Relaxed); }
pub fn watch(s: Sock) {
    door();
    for f in [libc::EVFILT_READ, libc::EVFILT_WRITE] { event(bell(), s as usize, f, libc::EV_ADD | libc::EV_CLEAR, 0); }
}
/// Is there anything that could ring?
pub fn belled() -> bool { bell() >= 0 }
/// Has it rung since somebody asked last?
pub fn rang() -> bool { bell() >= 0 && Alarm(bell()).calm() }
/// From another thread
pub fn ring() { Alarm(bell()).ring(); }
/// One descriptor that can be read from as soon as somebody has rung
pub struct Alarm(pub i32);
impl Alarm {
    pub fn new() -> Alarm { let q = unsafe { libc::kqueue() }; unsafe { libc::fcntl(q, libc::F_SETFD, libc::FD_CLOEXEC); } event(q, 0, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0); Alarm(q) }
    pub fn ring(&self) { event(self.0, 0, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER); }
    /// Everything that has happened is known now. Was there anything?
    pub fn calm(&self) -> bool {
        let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let mut any = false;
        loop { let mut e: [libc::kevent; 64] = unsafe { std::mem::zeroed() }; let n = unsafe { libc::kevent(self.0, std::ptr::null(), 0, e.as_mut_ptr(), 64, &now) }; any |= n > 0; if n < 64 { return any; } }
    }
}
/// A socket for which nobody waits, and which ends with this process. No signal if the other side is gone
pub fn socket(kind: i32) -> i32 {
    unsafe {
        let s = libc::socket(libc::AF_INET, kind, 0);
        if s >= 0 { let on = 1i32; libc::fcntl(s, libc::F_SETFL, libc::O_NONBLOCK); libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC); libc::setsockopt(s, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, &on as *const _ as *const _, 4); }
        s
    }
}
pub const QUIET: i32 = 0;
/// Wait on sockets and alarm kqueues with nanosecond precision so short waits wake immediately on events.
pub fn sleep(p: &mut [libc::pollfd], ns: u64) {
    if ns == 0 || p.len() > 8 {
        let ms = ns / 1_000_000;
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, ms.min(i32::MAX as u64) as i32); }
        return;
    }
    if unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, 0) } != 0 { return; }
    let q = unsafe { libc::kqueue() };
    if q < 0 {
        std::thread::sleep(std::time::Duration::from_nanos(ns));
        unsafe { libc::poll(p.as_mut_ptr(), p.len() as _, 0); }
        return;
    }
    let mut changes = [libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: std::ptr::null_mut() }; 16];
    let mut n = 0usize;
    for (idx, fd) in p.iter_mut().enumerate() {
        fd.revents = 0;
        if fd.events & libc::POLLIN != 0 {
            changes[n] = libc::kevent { ident: fd.fd as usize, filter: libc::EVFILT_READ, flags: libc::EV_ADD | libc::EV_ONESHOT, fflags: 0, data: 0, udata: idx as *mut libc::c_void };
            n += 1;
        }
        if fd.events & libc::POLLOUT != 0 {
            changes[n] = libc::kevent { ident: fd.fd as usize, filter: libc::EVFILT_WRITE, flags: libc::EV_ADD | libc::EV_ONESHOT, fflags: 0, data: 0, udata: idx as *mut libc::c_void };
            n += 1;
        }
    }
    let ts = libc::timespec { tv_sec: (ns / 1_000_000_000) as _, tv_nsec: (ns % 1_000_000_000) as _ };
    let mut out = [libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: std::ptr::null_mut() }; 16];
    let got = unsafe { libc::kevent(q, changes.as_ptr(), n as _, out.as_mut_ptr(), out.len() as _, &ts) };
    unsafe { libc::close(q); }
    if got > 0 {
        for ev in &out[..got as usize] {
            let idx = ev.udata as usize;
            if idx < p.len() {
                if ev.filter == libc::EVFILT_READ { p[idx].revents |= libc::POLLIN; }
                if ev.filter == libc::EVFILT_WRITE { p[idx].revents |= libc::POLLOUT; }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sleep_wakes_on_alarm_before_timeout() {
        let alarm = Alarm::new();
        let mut p = [libc::pollfd { fd: alarm.0, events: libc::POLLIN, revents: 0 }];
        alarm.ring();
        let t = std::time::Instant::now();
        sleep(&mut p, 50_000_000);
        assert!(t.elapsed().as_millis() < 25, "sleep did not wake promptly");
        assert!(alarm.calm());
        unsafe { libc::close(alarm.0); }
    }
}
