// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 对照两种 libc 的最小 ABI 客户端，只接受本次编出的同步 example-tool。
#[path = "../../../../benchmarks/native/pipe.rs"]
mod pipe;
use codex_modloader::{abi::*, json, serde_json};
use std::ffi::{CString, c_void};

unsafe extern "C" {
    fn dlopen(file: *const std::ffi::c_char, flags: i32) -> *mut c_void;
    fn dlsym(lib: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
}

fn bytes(s: &[u8]) -> Bytes {
    Bytes {
        data: s.as_ptr(),
        len: s.len(),
    }
}

// 仅夹具的注册和回调是同步的。缓冲区归本地实例，永不跨进程传递地址。
struct Slot {
    handle: u64,
    output: Option<Vec<u8>>,
}

unsafe extern "C" fn complete(ctx: *mut c_void, handle: u64, status: u32, data: Bytes) {
    let slot = unsafe { &mut *ctx.cast::<Slot>() };
    assert_eq!(slot.handle, handle);
    assert_eq!(status, Status::Ok as u32);
    assert!(slot.output.is_none() && !data.data.is_null() && data.len <= 16384);
    slot.output = Some(unsafe { std::slice::from_raw_parts(data.data, data.len) }.to_owned());
}

unsafe extern "C" fn register(ctx: *mut c_void, raw: *const Request) {
    let r = unsafe { &*raw };
    assert_eq!(r.event, Event::Service as u32);
    assert_eq!(r.target.len, b"cm/register".len());
    assert_eq!(
        unsafe { std::slice::from_raw_parts(r.target.data, r.target.len) },
        b"cm/register"
    );
    unsafe { complete(ctx, r.handle, r.status, r.data) }
}

struct Instance {
    _host: Box<HostApi>,
    slot: Box<Slot>,
    api: *const ModApi,
}

impl Instance {
    fn load(entry: ModEntry, role: &str) -> Self {
        let mut slot = Box::new(Slot {
            handle: 1,
            output: None,
        });
        let host = Box::new(HostApi {
            abi_major: ABI_MAJOR,
            abi_minor: ABI_MINOR,
            struct_size: size_of::<HostApi>() as u32,
            context: std::ptr::from_mut(&mut *slot).cast(),
            complete: Some(complete),
            request: Some(register),
            push_frame: None,
        });
        let (kind, resource) = if role == "tool-result" {
            ("content_rewrite", "tool_result")
        } else {
            ("input_rewrite", "input.submit")
        };
        let data = json!([{"id":role,"kind":kind,"resource":resource}]).to_string();
        let item = Resource {
            name: bytes(b"mode.txt"),
            data: bytes(data.as_bytes()),
        };
        let init = Init {
            struct_size: size_of::<Init>() as u32,
            state_dir: bytes(b""),
            config: bytes(b"{}"),
            resource_count: 1,
            resources: &item,
        };
        let mut api = std::ptr::null();
        assert_eq!(unsafe { entry(&*host, &init, &mut api) }, Status::Ok as u32);
        assert!(!api.is_null());
        let head = unsafe { &*api.cast::<ApiHeader>() };
        assert_eq!(
            (head.abi_major, head.abi_minor, head.struct_size),
            (ABI_MAJOR, ABI_MINOR, size_of::<ModApi>() as u32)
        );
        assert_eq!(slot.output.take().unwrap(), data.as_bytes());
        Self {
            _host: host,
            slot,
            api,
        }
    }

    fn invoke(&mut self, name: &str, text: &str) -> String {
        let api = unsafe { &*self.api };
        let payload = json!({"phase":"final","point":"input.submit","resource":"input.submit",
            "id":{"thread":"","turn":"","item":""},"kind":"user","tool":null,"text":text})
        .to_string();
        self.slot.handle += 1;
        let input = Request {
            handle: self.slot.handle,
            event: Event::Service as u32,
            target: bytes(name.as_bytes()),
            status: Status::Ok as u32,
            data: bytes(payload.as_bytes()),
        };
        unsafe { api.dispatch.unwrap()(api.context, &input) };
        let patch: serde_json::Value =
            serde_json::from_slice(&self.slot.output.take().unwrap()).unwrap();
        patch["text"].as_str().unwrap().to_owned()
    }
}

fn main() {
    let library = std::fs::canonicalize(std::env::var_os("M118_LIBRARY").unwrap()).unwrap();
    let path = CString::new(library.as_os_str().as_encoded_bytes()).unwrap();
    let image = unsafe { dlopen(path.as_ptr(), 2) };
    assert!(!image.is_null());
    let symbol = unsafe { dlsym(image, c"cm_mod_entry".as_ptr()) };
    assert!(!symbol.is_null());
    let entry: ModEntry = unsafe { std::mem::transmute(symbol) };
    let roles: Vec<(String, String)> =
        serde_json::from_str(&std::env::args().nth(1).unwrap()).unwrap();
    let mut active: Vec<_> = roles
        .into_iter()
        .map(|(owner, r)| {
            let module = Instance::load(entry, &r);
            (owner, r, module)
        })
        .collect();
    pipe::serve(|input| {
        if input == ":reload" {
            let (_, role, module) = &mut active[0];
            *role = if role == "tool-result" {
                "translate"
            } else {
                "suffix"
            }
            .into();
            *module = Instance::load(entry, role);
            return "reloaded".into();
        }
        let mut owners = vec![];
        let mut text = input.to_string();
        for (owner, role, module) in &mut active {
            if role != "tool-result" {
                text = module.invoke(&format!("{owner}/{role}"), &text);
                owners.push(owner.clone());
            }
        }
        json!([text, owners]).to_string()
    });
}
