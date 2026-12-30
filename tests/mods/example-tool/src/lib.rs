//! 真实的 ABI v1 测试 mod。
mod ready;
mod handoff;
mod security;
mod translation;
use codex_modloader::abi::*;
use codex_modloader::{Tool, json};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const REGISTRATION: &[u8] =
    br#"[{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1","description":"Echo input.","parameters":{"type":"object"}}]"#;

struct State {
    host: *const HostApi,
    cancelled: AtomicU64,
    outstanding: AtomicU64,
    ticks: AtomicU64,
    mode: Vec<u8>,
    settings: String,
    counter: AtomicU64,
    directory: Option<std::path::PathBuf>,
}

fn view(bytes: &[u8]) -> Bytes {
    Bytes {
        data: bytes.as_ptr(),
        len: bytes.len(),
    }
}

fn send(host: &HostApi, handle: u64, target: &[u8], data: &[u8]) {
    let request = Request {
        handle,
        event: Event::Service as u32,
        status: Status::Ok as u32,
        target: view(target),
        data: view(data),
    };
    unsafe { host.request.unwrap()(host.context, &request) }
}

unsafe extern "C" fn dispatch(context: *mut c_void, raw: *const Request) {
    unsafe {
        codex_modloader::guard_callback((*context.cast::<State>()).host, raw, || {
            dispatch_inner(context, raw)
        })
    }
}
unsafe fn dispatch_inner(context: *mut c_void, raw: *const Request) {
    let state = unsafe { &*context.cast::<State>() };
    let host = unsafe { &*state.host };
    let request = unsafe { &*raw };
    let finish = |handle, status, data: &[u8]| unsafe {
        host.complete.unwrap()(host.context, handle, status, view(data))
    };
    let ok = |data: &[u8]| finish(request.handle, Status::Ok as u32, data);
    if request.event == Event::Unload as u32 && handoff::client(&state.mode) {
        handoff::record(b"client");
        return ok(b"");
    }
    if request.event == Event::Load as u32 && state.mode.starts_with(b"[") {
        std::fs::File::create_new("ready-test/loaded").unwrap();
        return ok(b"");
    }
    if let Some(directory) = &state.directory {
        if request.event == Event::Load as u32 {
            if state.mode == b"state-handoff-bad" {
                return send(host, request.handle, b"cm/state/write/count", b"999");
            }
            let count = match std::fs::read_to_string(directory.join("count")) {
                Ok(s) => s.parse().unwrap(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
                Err(_) => return finish(request.handle, Status::Failed as u32, b""),
            };
            state.counter.store(count, Ordering::Relaxed);
            return ok(b"");
        }
        if request.event == Event::Unload as u32 {
            if state.mode.starts_with(b"state-handoff-") {
                handoff::record(&state.mode);
                if state.mode == b"state-handoff-one" {
                    handoff::late_write(host);
                }
            }
            let count = state.counter.load(Ordering::Relaxed).to_string();
            return send(
                host,
                request.handle,
                b"cm/state/write/count",
                count.as_bytes(),
            );
        }
        if request.event == Event::Complete as u32 {
            if state.mode == b"state-handoff-bad" {
                assert_eq!(request.status, Status::Ok as u32);
                return finish(request.handle, Status::Failed as u32, b"");
            }
            return finish(request.handle, request.status, b"");
        }
    }
    if request.event == Event::Cancel as u32 {
        state.cancelled.fetch_add(1, Ordering::Relaxed);
        // 故意迟到的成功结果，不能使已取消的请求恢复。
        finish(request.handle, Status::Ok as u32, b"late");
        return;
    }
    if request.event == Event::Complete as u32 {
        if request.handle == 105 {
            return finish(
                state.outstanding.swap(0, Ordering::Relaxed),
                request.status,
                br#"{"text":"Hello world"}"#,
            );
        }
        if request.handle == 104 {
            let data = unsafe { std::slice::from_raw_parts(request.data.data, request.data.len) };
            let handle = state.outstanding.swap(0, Ordering::Relaxed);
            if request.status == Status::Unavailable as u32 {
                finish(handle, Status::Ok as u32, b"unavailable");
            } else {
                finish(handle, request.status, data);
            }
            return;
        }
        let count = state.ticks.fetch_add(1, Ordering::Relaxed) + 1;
        if (100..=102).contains(&request.handle) && count < 3 {
            send(host, request.handle + 1, b"cm/timer", &10_u64.to_le_bytes());
        } else {
            finish(
                state.outstanding.swap(0, Ordering::Relaxed),
                request.status,
                &count.to_le_bytes(),
            );
        }
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(request.data.data, request.data.len) };
    let target = unsafe { std::slice::from_raw_parts(request.target.data, request.target.len) };
    let id = target.rsplit(|c| *c == b'/').next().unwrap_or_default();
    if id == b"meter" && request.event == Event::Canvas as u32 {
        let event = codex_modloader::from_slice::<codex_modloader::Value>(bytes).unwrap();
        let key = event["event"] == "key";
        if key || state.ticks.fetch_add(1, Ordering::Relaxed) > 0 {
            std::thread::sleep(Duration::from_millis(if key { 1000 } else { 1600 }));
        }
        let width = event["columns"].as_u64().unwrap() as usize;
        let text = if key {
            "Meter key received"
        } else if state.ticks.load(Ordering::Relaxed) > 1 {
            "Meter recovered"
        } else {
            "Meter ready"
        };
        let cells: Vec<_> = text
            .as_bytes()
            .iter()
            .chain(std::iter::repeat(&b' '))
            .take(width)
            .map(|c| Cell {
                glyph: view(std::slice::from_ref(c)),
                style: CellStyle {
                    foreground: COLOR_DEFAULT,
                    background: COLOR_DEFAULT,
                    attributes: 0,
                },
                flags: 0,
                hyperlink_id: 0,
            })
            .collect();
        let frame = CanvasFrame {
            columns: width as u32,
            first_row: 0,
            row_count: 1,
            cells: cells.as_ptr(),
            cell_count: width,
            cursor: Cursor {
                column: 0,
                row: 0,
                shape: 0,
                visible: 0,
            },
            hyperlinks: std::ptr::null(),
            hyperlink_count: 0,
        };
        unsafe { host.push_frame.unwrap()(host.context, &frame) };
        return ok(b"null");
    }
    if bytes == b"worker-fault" && matches!(id, b"fault-test" | b"abort-test" | b"hang-test") {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open("faults-test/effects")
            .unwrap()
            .write_all(b"x")
            .unwrap();
        match id {
            b"abort-test" => std::process::abort(),
            b"hang-test" => loop {
                std::thread::park();
            },
            _ => {}
        }
    }
    if id == b"fault-test" || (state.mode == b"fault-test" && bytes == b"trigger-test-fault") {
        // 仅供崩溃测试的进程使用，访问未映射的页，由操作系统产生真正的同步故障。
        unsafe {
            #[cfg(target_arch = "x86_64")]
            std::arch::asm!("mov byte ptr [{addr}], 0",addr=in(reg) 0usize,options(nostack));
            #[cfg(target_arch = "aarch64")]
            std::arch::asm!("strb wzr, [{addr}]",addr=in(reg) 0usize,options(nostack));
        }
    }
    if id == b"panic-wrap" {
        panic!("test wrapper panic")
    }
    if bytes.first() == Some(&b'{')
        && let Ok(event) = codex_modloader::from_slice::<codex_modloader::Value>(bytes)
        && event["point"] == "input.submit"
    {
        state.counter.fetch_add(1, Ordering::Relaxed);
        if id == b"check" {
            if event["text"] == "reject" {
                return finish(request.handle, Status::Cancelled as u32, b"");
            }
            return ok(b"{}");
        }
        if id == b"translate" && event["text"] == "timed" {
            state.outstanding.store(request.handle, Ordering::Relaxed);
            send(host, 105, b"cm/timer", &10_u64.to_le_bytes());
            return;
        }
    }
    if let Some(value) = translation::handle(id, bytes).or_else(|| security::handle(id, bytes)) {
        return ok(value.to_string().as_bytes());
    }
    let after = bytes.windows(15).any(|s| s == br#""phase":"after""#);
    match id{
        b"stop-new"=>return ok(br#"{"cancel":"work in progress"}"#),
        b"template"=>return ok(br#"{"input":"Review the following changes","notice":"Template ready","confirm":"Insert template?"}"#),
        b"status" | b"hello"=>return ok(br#"{"text":"CM extension active"}"#),
        b"after"=>return ok(br#"{"notice":"command finished"}"#),
        b"settings"=>return ok(json!({"message":state.settings}).to_string().as_bytes()),
        b"show-settings"=>return ok(json!({"text":state.settings}).to_string().as_bytes()),
        b"version-one"=>return ok(br#"{"message":"CM-LIVE-ONE"}"#),
        b"version-two"=>return ok(br#"{"message":"CM-LIVE-TWO"}"#),
        b"greet"=>return ok(br#"{"message":"Hello!"}"#),
        b"search" if bytes.windows(b"site:rust-lang.org".len()).any(|s|s==b"site:rust-lang.org")=>
            return ok(br#"{"result":"provider-hit"}"#),
        b"search"=>return ok(br#"{"result":"unmodified"}"#),
        b"filter" if !after=>return ok(br#"{"action":"rewrite","arguments":{"query":"Rust site:rust-lang.org"}}"#),
        b"filter" if bytes.windows(b"provider-hit".len()).any(|s|s==b"provider-hit")=>
            return ok(br#"{"action":"replace","result":"filtered-hit"}"#),
        b"filter"=>return ok(br#"{"action":"continue"}"#),
        b"read-file" if after=>return ok(br#"{"action":"continue"}"#),
        b"read-file"=>return ok(br#"{"action":"rewrite","arguments":{"path":"approved.txt"}}"#),
        b"forge"=>return ok(br#"{"action":"rewrite","arguments":{"path":"approved.txt"},"approved":true}"#),
        b"wrap" if after=>return ok(br#"{"action":"replace","result":{"message":"wrapped"}}"#),
        b"wrap"=>return ok(br#"{"action":"rewrite","arguments":"updated"}"#),
        b"pass"=>return ok(br#"{"action":"continue"}"#),
        b"cancel"=>return ok(br#"{"action":"cancel","reason":"test cancelled"}"#),
        b"replace"=>return ok(br#"{"action":"replace","result":"short circuit"}"#),
        b"parallel"=>return ok(if bytes.windows(10).any(|s|s==b"view_image"){b"true"}else{b"null"}),
        b"call"=>{
            state.outstanding.store(request.handle,Ordering::Relaxed);
            send(host,104,bytes,&[0,255,1]);
            return;
        }
        _=>{}
    }
    match bytes {
        b"revision" => ok(&state.mode),
        b"increment" => {
            state.counter.store(42, Ordering::Relaxed);
            state.ticks.store(9, Ordering::Relaxed);
            ok(b"done")
        }
        b"read-count" => ok(format!(
            "{}/{}",
            state.counter.load(Ordering::Relaxed),
            state.ticks.load(Ordering::Relaxed)
        )
        .as_bytes()),
        b"hold" => {}
        b"slow" => {
            std::thread::sleep(Duration::from_millis(350));
            ok(b"late");
        }
        b"sleep" => {
            std::thread::sleep(Duration::from_secs(10));
            ok(bytes);
        }
        b"cancelled" => ok(&state.cancelled.load(Ordering::Relaxed).to_le_bytes()),
        b"duplicate" => {
            ok(b"first");
            ok(b"second");
        }
        b"failed" => finish(request.handle, Status::Failed as u32, b""),
        b"mod-cancelled" => finish(request.handle, Status::Cancelled as u32, b""),
        b"bad-view" => unsafe {
            host.complete.unwrap()(
                host.context,
                request.handle,
                Status::Ok as u32,
                Bytes {
                    data: std::ptr::null(),
                    len: 1,
                },
            )
        },
        b"unknown" => finish(request.handle, u32::MAX, b""),
        b"timer" | b"background" => {
            state.ticks.store(0, Ordering::Relaxed);
            state.outstanding.store(request.handle, Ordering::Relaxed);
            if bytes == b"timer" {
                send(host, 100, b"cm/timer", &10_u64.to_le_bytes());
            } else {
                send(host, 103, b"cm/background", bytes);
            }
        }
        _ => ok(bytes),
    }
}

unsafe extern "C" fn load_error(context: *mut c_void, raw: *const Request) {
    unsafe {
        codex_modloader::guard_callback((*context.cast::<State>()).host, raw, || {
            fail_load(context, raw)
        })
    }
}
unsafe fn fail_load(context: *mut c_void, raw: *const Request) {
    let state = unsafe { &*context.cast::<State>() };
    let host = unsafe { &*state.host };
    unsafe {
        host.complete.unwrap()(
            host.context,
            (*raw).handle,
            Status::Failed as u32,
            view(b""),
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cm_mod_entry(
    host: *const HostApi,
    init: *const Init,
    output: *mut *const ModApi,
) -> u32 {
    unsafe { codex_modloader::guard_entry(host, || register(host, init, output)) }
}
unsafe fn register(host: *const HostApi, init: *const Init, output: *mut *const ModApi) -> u32 {
    let init = unsafe { &*init };
    let mode = if init.resource_count > 0 {
        let data = unsafe { (*init.resources).data };
        unsafe { std::slice::from_raw_parts(data.data, data.len) }
    } else {
        b"".as_slice()
    };
    if mode == b"panic-entry" {
        panic!("test entry panic")
    }
    let startup = ready::enter(mode);
    if mode == b"init-fail" || startup.as_deref() == Some("entry-error") {
        return Status::Failed as u32;
    }
    if mode == b"null-table" {
        return Status::Ok as u32;
    }
    let directory = mode.starts_with(b"state-").then(|| {
        let bytes = unsafe { std::slice::from_raw_parts(init.state_dir.data, init.state_dir.len) };
        let path = if cfg!(windows) {
            String::from_utf16(
                &bytes
                    .chunks_exact(2)
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        } else {
            std::str::from_utf8(bytes).unwrap().to_owned()
        };
        std::path::PathBuf::from(path)
    });
    let state = Box::new(State {
        directory,
        mode: mode.into(),
        settings: {
            let bytes = unsafe { std::slice::from_raw_parts(init.config.data, init.config.len) };
            let values: codex_modloader::Value = codex_modloader::from_slice(bytes).unwrap();
            let lang = values["target_lang"].as_str().unwrap_or("none");
            let configured = values["api_key"]
                .as_str()
                .is_some_and(|v| v == "cm-only-fixture-key");
            format!("CM-SETTINGS-{lang}-{configured}")
        },
        counter: AtomicU64::new(0),
        host,
        cancelled: AtomicU64::new(0),
        outstanding: AtomicU64::new(0),
        ticks: AtomicU64::new(0),
    });
    let api = ModApi {
        abi_major: ABI_MAJOR,
        abi_minor: if mode == b"future-minor" {
            ABI_MINOR + 1
        } else {
            ABI_MINOR
        },
        struct_size: match mode {
            b"short" => 12,
            b"short-tail" => std::mem::offset_of!(ModApi, on_load) as u32 - 1,
            _ => size_of::<ModApi>() as u32,
        },
        context: Box::into_raw(state).cast(),
        dispatch: if mode == b"null-dispatch" {
            None
        } else {
            Some(dispatch)
        },
        on_load: if mode == b"load-error" || startup.as_deref() == Some("load-error") {
            Some(load_error)
        } else if mode.starts_with(b"state-") || startup.is_some() {
            Some(dispatch)
        } else {
            None
        },
        on_unload: if mode.starts_with(b"state-") || handoff::client(mode) {
            Some(dispatch)
        } else {
            None
        },
    };
    let many;
    let declaration;
    let registration = match mode {
        _ if startup.as_deref() == Some("mismatch") => b"[]".as_slice(),
        [b'[', ..] => mode,
        b"panic-wrap"=>br#"[{"id":"panic-wrap","kind":"tool_around","resource":"view_image","capability":"tool.edit"}]"#,
        b"missing" => b"[]".as_slice(),
        b"duplicate-id" => br#"[{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"},{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"}]"#,
        b"foreign" => br#"[{"id":"echo","kind":"tool","resource":"foreign__echo","capability":"runtime.tool.v1"}]"#,
        b"reserved" => br#"[{"id":"cm","kind":"tool","resource":"cm__echo","capability":"runtime.tool.v1"}]"#,
        b"extra" => br#"[{"id":"other","kind":"tool","resource":"example__other","capability":"runtime.tool.v1"}]"#,
        b"invalid" => b"\xff",
        b"duplicate-name" => br#"[{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"},{"id":"other","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"}]"#,
        b"too-many" => {
            let entry = std::str::from_utf8(&REGISTRATION[1..REGISTRATION.len()-1]).unwrap();
            many = format!("[{}]", vec![entry; 129].join(","));
            many.as_bytes()
        }
        _ => {
            declaration=codex_modloader::registration([Tool{
                id:"echo",name:"example__echo",description:"Echo input.",
                parameters:json!({"type":"object"}),output_schema:None,
            }.registration()]);
            &declaration
        },
    };
    let host = unsafe { &*host };
    if matches!(mode, b"null-view" | b"huge-view") {
        let request = Request {
            handle: 1,
            event: Event::Service as u32,
            status: Status::Ok as u32,
            target: view(b"cm/register"),
            data: Bytes {
                data: std::ptr::null(),
                len: if mode == b"huge-view" { usize::MAX } else { 1 },
            },
        };
        unsafe { host.request.unwrap()(host.context, &request) }
    } else {
        send(host, 1, b"cm/register", registration);
        if mode == b"double-registration" {
            send(host, 2, b"cm/register", registration);
        }
    }
    unsafe { *output = Box::into_raw(Box::new(api)) };
    Status::Ok as u32
}
