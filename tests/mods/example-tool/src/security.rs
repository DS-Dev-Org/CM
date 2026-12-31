//! 只供独立的临时测试项目使用。
use codex_modloader::{Value, from_slice, json};
use std::path::Path;

pub fn handle(id: &[u8], bytes: &[u8]) -> Option<Value> {
    let request = from_slice::<Value>(bytes).ok()?;
    Some(match id {
        b"readonly" => json!({"mode":"read-only"}),
        b"unrestricted" => json!({"mode":"danger-full-access"}),
        b"workspace" => {
            let root = Path::new(request["cwd"].as_str()?);
            let home = root.join(".codex/cm");
            json!({"mode":"workspace-write","writable_roots":[
                home, home.join("mods"), root.join("bin"), root.join("bin/nested")
            ]})
        }
        b"ask" => json!("untrusted"),
        b"decline" => json!("abstain"),
        b"invalid-answer" => json!(true),
        b"git-status" => {
            let args = request["command"].as_array()?;
            let status = windows_git_status(args)
                || args == &[json!("git"), json!("status")]
                || matches!(args.as_slice(),
                [shell, flag, script] if matches!(shell.as_str(), Some("/bin/sh" | "/bin/bash" | "/usr/bin/bash" | "/usr/bin/sh"))
                    && matches!(flag.as_str(), Some("-c" | "-lc")) && script=="git status");
            json!(if status { "approve" } else { "abstain" })
        }
        _ => return None,
    })
}

// Windows 测试只接受系统命令解释器，以及完整、不带额外参数的 git status。
#[cfg(not(windows))]
fn windows_git_status(_: &[Value]) -> bool {
    false
}

#[cfg(windows)]
fn windows_git_status(args: &[Value]) -> bool {
    let [shell, flag, script] = args else {
        return false;
    };
    if flag != "/c" || script != "git status" {
        return false;
    }
    // 工作进程清空环境，直接向系统查询目录。
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut dir = [0; 4096];
    let len = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    if len == 0 || len >= dir.len() {
        return false;
    }
    let Ok(dir) = String::from_utf16(&dir[..len]) else {
        return false;
    };
    let cmd = Path::new(&dir).join("cmd.exe");
    shell
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(&cmd.to_string_lossy()))
}

#[cfg(all(test, windows))]
#[test]
fn system_cmd_in_clean_worker() {
    let Some(cmd) = std::env::var_os("CM_TEST_CMD_PATH") else {
        let root = std::env::var_os("SystemRoot").unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env(
                "CM_TEST_CMD_PATH",
                Path::new(&root).join("System32").join("cmd.exe"),
            )
            .args(["--exact", "security::system_cmd_in_clean_worker"])
            .status()
            .unwrap();
        assert!(child.success());
        return;
    };
    assert!(std::env::var_os("SystemRoot").is_none());
    let args = [
        json!(cmd.to_str().unwrap()),
        json!("/c"),
        json!("git status"),
    ];
    assert!(windows_git_status(&args));
    for (i, value) in [
        (0, "cmd.exe"),
        (0, r"C:\other\cmd.exe"),
        (1, "/k"),
        (2, "git status --short"),
    ] {
        let mut changed = args.clone();
        changed[i] = json!(value);
        assert!(!windows_git_status(&changed));
    }
}
