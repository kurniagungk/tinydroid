//! Fallback microphone backend for platforms without a native implementation yet.
use super::Backend;

pub struct StubBackend;

impl Backend for StubBackend {
    fn open(&mut self, _rate: u32, _ch: u32) -> Result<(u32, u32), String> { Err("microphone backend not implemented on this platform".into()) }
    fn start(&mut self) -> Result<(), String> { Err("microphone backend not implemented on this platform".into()) }
    fn pull(&mut self, _dst: &mut Vec<i16>) -> Result<usize, String> { Ok(0) }
    fn stop(&mut self) {}
    fn close(&mut self) {}
}
