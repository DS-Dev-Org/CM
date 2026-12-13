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
fn windows_git_status(args: &[Value]) -> bool {
    let [shell, flag, script] = args else {
        return false;
    };
    if !cfg!(windows) || flag != "/c" || script != "git status" {
        return false;
    }
    let Some(root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let cmd = Path::new(&root).join("System32").join("cmd.exe");
    shell
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(&cmd.to_string_lossy()))
}
