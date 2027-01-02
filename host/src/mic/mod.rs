//! Host-side native microphone backend, disabled unless opted in.
#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(target_os = "macos"))]
mod stub;

pub trait Backend {
    fn open(&mut self, rate: u32, ch: u32) -> Result<(u32, u32), String>;
    fn start(&mut self) -> Result<(), String>;
    fn pull(&mut self, dst: &mut Vec<i16>) -> Result<usize, String>;
    fn stop(&mut self);
    fn close(&mut self);
}

pub struct MicHost {
    enabled: bool,
    backend: Box<dyn Backend>,
}

impl MicHost {
    pub fn new(enabled: bool) -> MicHost {
        #[cfg(target_os = "macos")]
        let backend: Box<dyn Backend> = Box::new(mac::AvMicBackend::new());
        #[cfg(not(target_os = "macos"))]
        let backend: Box<dyn Backend> = Box::new(stub::StubBackend);
        MicHost { enabled, backend }
    }

    pub fn open(&mut self, rate: u32, ch: u32) -> Result<(u32, u32), String> {
        if !self.enabled { return Err("microphone disabled".into()); }
        self.backend.open(rate, ch)
    }

    pub fn start(&mut self) -> Result<(), String> {
        if !self.enabled { return Err("microphone disabled".into()); }
        self.backend.start()
    }

    pub fn pull(&mut self, dst: &mut Vec<i16>) -> Result<usize, String> {
        if !self.enabled { return Ok(0); }
        self.backend.pull(dst)
    }

    pub fn stop(&mut self) { self.backend.stop(); }
    pub fn close(&mut self) { self.backend.close(); }
}

impl Drop for MicHost {
    fn drop(&mut self) {
        self.backend.stop();
        self.backend.close();
    }
}
