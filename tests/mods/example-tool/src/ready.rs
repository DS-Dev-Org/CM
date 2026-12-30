//! 真实动态库各有自己的静态区。仅在测试父进程准备的私有目录内同步。
use std::path::Path;
use std::time::{Duration, Instant};

pub fn enter(mode: &[u8]) -> Option<String> {
    let root = Path::new("ready-test");
    if !mode.starts_with(b"[") || !root.is_dir() {
        return None;
    }
    let entries = codex_modloader::from_slice::<codex_modloader::Value>(mode).unwrap();
    let owner = match entries[0]["resource"].as_str()? {
        "alpha/echo" => "alpha",
        "bravo/echo" => "bravo",
        "charlie/echo" => "charlie",
        "delta/echo" => "delta",
        _ => return None,
    };
    std::fs::File::create_new(root.join(owner)).unwrap();
    let case = std::fs::read_to_string(root.join("case")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let wait = |name| {
        while !root.join(name).exists() {
            assert!(Instant::now() < deadline, "entry barrier");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    match owner {
        "alpha" => {
            wait("delta");
            return Some(case);
        }
        "delta" => {
            wait("alpha");
            // A 已就绪时，B、C 不应被尚未完成的 D 挡住。
            if case == "success" {
                wait("bravo");
                wait("charlie");
            }
        }
        _ => assert!(root.join("loaded").exists(), "dependency not ready"),
    }
    None
}
