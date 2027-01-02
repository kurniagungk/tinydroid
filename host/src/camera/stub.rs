//! Fallback camera backend for targets without native capture support.
use super::Backend;
use tinydroid_core::fw::camera::CamInfo;

pub struct StubBackend;
impl Backend for StubBackend {
    fn enumerate(&mut self) -> Vec<CamInfo> { vec![] }
    fn open(&mut self, _id: u32, _w: u32, _h: u32, _fps: u32) -> Result<(u32, u32, u32), String> { Err("camera unsupported on this platform".into()) }
    fn start(&mut self, _id: u32) -> Result<(), String> { Err("camera unsupported on this platform".into()) }
    fn pull(&mut self, _id: u32, _dst: &mut Vec<u8>) -> Result<Option<(u32, u32, i64)>, String> { Ok(None) }
    fn stop(&mut self, _id: u32) {}
    fn close(&mut self, _id: u32) {}
}
