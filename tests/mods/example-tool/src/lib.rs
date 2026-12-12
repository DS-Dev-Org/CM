//! 真实的 ABI v1 测试 mod。
use codex_modloader::abi::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const REGISTRATION: &[u8] =
    br#"[{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"}]"#;

struct State {
    host: *const HostApi,
    cancelled: AtomicU64,
    outstanding: AtomicU64,
    ticks: AtomicU64,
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
    let state = unsafe { &*context.cast::<State>() };
    let host = unsafe { &*state.host };
    let request = unsafe { &*raw };
    let finish = |handle, status, data: &[u8]| unsafe {
        host.complete.unwrap()(host.context, handle, status, view(data))
    };
    let ok = |data: &[u8]| finish(request.handle, Status::Ok as u32, data);
    if request.event == Event::Cancel as u32 {
        state.cancelled.fetch_add(1, Ordering::Relaxed);
        finish(request.handle, Status::Cancelled as u32, b"");
        return;
    }
    if request.event == Event::Complete as u32 {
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
    match bytes {
        b"hold" => {}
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
    let init = unsafe { &*init };
    let mode = if init.resource_count > 0 {
        let data = unsafe { (*init.resources).data };
        unsafe { std::slice::from_raw_parts(data.data, data.len) }
    } else {
        b"".as_slice()
    };
    if mode == b"init-fail" {
        return Status::Failed as u32;
    }
    if mode == b"null-table" {
        return Status::Ok as u32;
    }
    let state = Box::new(State {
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
        struct_size: if mode == b"short" {
            12
        } else {
            size_of::<ModApi>() as u32
        },
        context: Box::into_raw(state).cast(),
        dispatch: if mode == b"null-dispatch" {
            None
        } else {
            Some(dispatch)
        },
        on_load: if mode == b"load-error" {
            Some(load_error)
        } else {
            None
        },
        on_unload: None,
    };
    let registration = match mode {
        b"missing" => b"[]".as_slice(),
        b"duplicate-id" => br#"[{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"},{"id":"echo","kind":"tool","resource":"example__echo","capability":"runtime.tool.v1"}]"#,
        b"foreign" => br#"[{"id":"echo","kind":"tool","resource":"foreign__echo","capability":"runtime.tool.v1"}]"#,
        b"reserved" => br#"[{"id":"cm","kind":"tool","resource":"cm__echo","capability":"runtime.tool.v1"}]"#,
        b"extra" => br#"[{"id":"other","kind":"tool","resource":"example__other","capability":"runtime.tool.v1"}]"#,
        b"invalid" => b"\xff",
        _ => REGISTRATION,
    };
    send(unsafe { &*host }, 1, b"cm/register", registration);
    unsafe { *output = Box::into_raw(Box::new(api)) };
    Status::Ok as u32
}
