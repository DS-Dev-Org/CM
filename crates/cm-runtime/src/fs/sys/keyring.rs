// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只使用 CM 自己的随机条目名。密钥不经过命令行参数和诊断输出。
pub(crate) const VIA_PARENT: bool = cfg!(all(target_os = "macos", feature = "shared-host"));

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    pub(crate) const NAME: &str = "Windows Credential Manager";

    fn target(id: &str) -> Vec<u16> {
        format!("CodexModloader/{id}\0").encode_utf16().collect()
    }

    pub(crate) fn store(id: &str, value: &str) -> bool {
        let mut target = target(id);
        let item = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: value.len() as u32,
            CredentialBlob: value.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        unsafe { CredWriteW(&item, 0) != 0 }
    }

    pub(crate) fn lookup(id: &str) -> Option<String> {
        let mut ptr = std::ptr::null_mut();
        if unsafe { CredReadW(target(id).as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) } == 0 {
            return None;
        }
        // CredReadW 分配一块连续内存，在释放前只复制本条目的 UTF-8 数据。
        unsafe {
            let item = &*ptr;
            let result = if item.CredentialBlob.is_null()
                || !(1..=2048).contains(&item.CredentialBlobSize)
            {
                None
            } else {
                let bytes = std::slice::from_raw_parts(
                    item.CredentialBlob,
                    item.CredentialBlobSize as usize,
                );
                std::str::from_utf8(bytes).ok().map(str::to_owned)
            };
            CredFree(ptr.cast());
            result
        }
    }

    pub(crate) fn clear(id: &str) {
        unsafe {
            CredDeleteW(target(id).as_ptr(), CRED_TYPE_GENERIC, 0);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::Write;
    use std::process::{Command, Stdio};
    pub(crate) const NAME: &str = "Secret Service";

    fn request(action: &str, id: &str, value: Option<&str>) -> Option<Vec<u8>> {
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS")?;
        let mut cmd = Command::new("/usr/bin/secret-tool");
        cmd.arg(action);
        if value.is_some() {
            cmd.arg("--label=Codex Modloader");
        }
        let mut child = cmd
            .args(["application", "CodexModloader", "entry", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut pipe = child.stdin.take()?;
        let sent = value.is_none_or(|v| pipe.write_all(v.as_bytes()).is_ok());
        drop(pipe);
        let out = child.wait_with_output().ok()?;
        (sent && out.status.success()).then_some(out.stdout)
    }

    pub(crate) fn store(id: &str, value: &str) -> bool {
        request("store", id, Some(value)).is_some()
    }
    pub(crate) fn lookup(id: &str) -> Option<String> {
        String::from_utf8(request("lookup", id, None)?).ok()
    }
    pub(crate) fn clear(id: &str) {
        let _ = request("clear", id, None);
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    pub(crate) const NAME: &str = "macOS Keychain";
    const SERVICE: &str = "CodexModloader";

    pub(crate) fn store(id: &str, value: &str) -> bool {
        set_generic_password(SERVICE, id, value.as_bytes()).is_ok()
    }

    pub(crate) fn lookup(id: &str) -> Option<String> {
        String::from_utf8(get_generic_password(SERVICE, id).ok()?).ok()
    }

    pub(crate) fn clear(id: &str) {
        let _ = delete_generic_password(SERVICE, id);
    }

    #[test]
    fn keychain_roundtrip_and_delete() {
        let id = crate::profile::temporary("keychain-test");
        assert!(store(&id, "cm test value"));
        let read = lookup(&id);
        clear(&id);
        assert_eq!(read.as_deref(), Some("cm test value"));
        assert!(lookup(&id).is_none());
    }
}

pub(crate) use platform::{NAME, clear, lookup, store};
