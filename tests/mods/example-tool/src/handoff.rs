//! 只有交接用例的私有包设置同步目录。
use super::{HostApi, send};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant};

pub fn client(mode: &[u8]) -> bool {
    mode.starts_with(b"[") && mode.windows(14).any(|v| v == b"handoff/client")
}

pub fn record(name: &[u8]) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open("handoff-test/order")
        .unwrap();
    writeln!(file, "{}", std::str::from_utf8(name).unwrap()).unwrap();
}

pub fn late_write(host: &HostApi) {
    // 运行时让旧库和 HostApi 常驻，旧实例的弱引用在交接后必须失效。
    let address = std::ptr::from_ref(host) as usize;
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(30);
        while !std::path::Path::new("handoff-test/release").exists() {
            if Instant::now() >= until {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let host = unsafe { &*(address as *const HostApi) };
        send(host, 99, b"cm/state/write/count", b"777");
        File::create_new("handoff-test/sent").unwrap();
    });
}
