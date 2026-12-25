//! FFI to the C++ PipeWire bridge (cpp/pw_bridge.cpp + pw-video-simple-interface).

use std::ffi::{CStr, CString, c_char, c_int, c_void};

#[repr(C)]
struct PwOptions {
    width: c_int,
    height: c_int,
    fps: c_int,
    node_name: *const c_char,
    node_desc: *const c_char,
    app_name: *const c_char,
    verbose: c_int,
}

#[repr(C)]
struct PwBridgeRaw {
    _private: [u8; 0],
}

type FrameCb = unsafe extern "C" fn(*mut u8, c_int, c_int, c_int, *mut c_void);
type StateCb = extern "C" fn(c_int, *mut c_void);

unsafe extern "C" {
    fn pw_bridge_create(
        opt: *const PwOptions,
        frame_cb: Option<FrameCb>,
        state_cb: Option<StateCb>,
        user: *mut c_void,
    ) -> *mut PwBridgeRaw;
    fn pw_bridge_start(bridge: *mut PwBridgeRaw) -> c_int;
    fn pw_bridge_run(bridge: *mut PwBridgeRaw);
    fn pw_bridge_quit(bridge: *mut PwBridgeRaw);
    fn pw_bridge_stop(bridge: *mut PwBridgeRaw);
    fn pw_bridge_error(bridge: *mut PwBridgeRaw) -> *const c_char;
    fn pw_bridge_last_create_error() -> *const c_char;
    fn pw_bridge_destroy(bridge: *mut PwBridgeRaw);
}

pub struct PwBridge {
    raw: *mut PwBridgeRaw,
}

unsafe impl Send for PwBridge {}

impl PwBridge {
    pub fn create(
        width: i32,
        height: i32,
        fps: i32,
        node: &str,
        desc: &str,
        verbose: bool,
        frame_cb: FrameCb,
        state_cb: Option<StateCb>,
        user: *mut c_void,
    ) -> Result<Self, String> {
        let node = CString::new(node).map_err(|_| "node name contains NUL".to_owned())?;
        let desc = CString::new(desc).map_err(|_| "description contains NUL".to_owned())?;
        let app = CString::new("pw-live-danmaku").unwrap();
        let opt = PwOptions {
            width,
            height,
            fps,
            node_name: node.as_ptr(),
            node_desc: desc.as_ptr(),
            app_name: app.as_ptr(),
            verbose: i32::from(verbose),
        };
        let raw = unsafe { pw_bridge_create(&opt, Some(frame_cb), state_cb, user) };
        if raw.is_null() {
            let detail = unsafe {
                let p = pw_bridge_last_create_error();
                if p.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            return Err(if detail.is_empty() {
                "cannot create PipeWire video node".into()
            } else {
                format!("cannot create PipeWire video node: {detail}")
            });
        }
        Ok(Self { raw })
    }

    pub fn start(&self) -> Result<(), String> {
        let rc = unsafe { pw_bridge_start(self.raw) };
        if rc == 0 { Ok(()) } else { Err(self.error()) }
    }

    pub fn raw_usize(&self) -> usize {
        self.raw as usize
    }

    pub fn error(&self) -> String {
        unsafe {
            let p = pw_bridge_error(self.raw);
            if p.is_null() {
                "unknown error".into()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }
}

pub fn run_bridge(ptr: usize) {
    unsafe { pw_bridge_run(ptr as *mut PwBridgeRaw) };
}

pub fn quit_bridge(ptr: usize) {
    unsafe { pw_bridge_quit(ptr as *mut PwBridgeRaw) };
}

impl Drop for PwBridge {
    fn drop(&mut self) {
        unsafe {
            pw_bridge_quit(self.raw);
            pw_bridge_stop(self.raw);
            pw_bridge_destroy(self.raw);
        }
    }
}
