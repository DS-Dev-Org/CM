// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use super::{DispatchError, worker::Instance};
use crate::{LoadError, loader, manifest::Contribution, state};
use cm_abi::{
    ApiHeader, Bytes, DispatchFn, Event, HostApi, Init, ModApi, Request, Resource, Status,
};

pub(super) struct Callbacks {
    context: *mut c_void,
    dispatch: DispatchFn,
    pub on_load: DispatchFn,
    pub on_unload: DispatchFn,
}

// ABI 允许在任意 worker 上回调。Instance 的 gate 执行清单声明的重入策略。
unsafe impl Send for Callbacks {}
unsafe impl Sync for Callbacks {}

fn view(bytes: &[u8]) -> Bytes {
    Bytes {
        data: bytes.as_ptr(),
        len: bytes.len(),
    }
}

unsafe fn copy(data: Bytes, limit: usize) -> Option<Vec<u8>> {
    if data.len == 0 {
        return Some(Vec::new());
    }
    if data.len > limit || data.data.is_null() {
        return None;
    }
    // 调用期间的可读性由 ABI 提供方保证。
    Some(unsafe { std::slice::from_raw_parts(data.data, data.len) }.to_vec())
}

impl Callbacks {
    unsafe fn read(table: *const ModApi) -> Result<Self, String> {
        if table.is_null() || !table.is_aligned() {
            return Err("ModApi: null or misaligned pointer".into());
        }
        let header = unsafe { table.cast::<ApiHeader>().read() };
        if header.abi_major != cm_abi::ABI_MAJOR || header.abi_minor > cm_abi::ABI_MINOR {
            return Err(format!(
                "ModApi: unsupported ABI {}.{}",
                header.abi_major, header.abi_minor
            ));
        }
        let available =
            |offset| cm_abi::field_available(header.struct_size, offset, size_of::<DispatchFn>());
        if !available(offset_of!(ModApi, dispatch)) {
            return Err("ModApi: struct_size does not cover dispatch".into());
        }
        // 只读前缀中存在的字段，避免给旧版小表创建完整结构引用。
        let dispatch = unsafe { std::ptr::addr_of!((*table).dispatch).read() };
        if dispatch.is_none() {
            return Err("ModApi: missing dispatch callback".into());
        }
        Ok(Self {
            context: unsafe { std::ptr::addr_of!((*table).context).read() },
            dispatch,
            on_load: if available(offset_of!(ModApi, on_load)) {
                unsafe { std::ptr::addr_of!((*table).on_load).read() }
            } else {
                None
            },
            on_unload: if available(offset_of!(ModApi, on_unload)) {
                unsafe { std::ptr::addr_of!((*table).on_unload).read() }
            } else {
                None
            },
        })
    }

    pub fn call(&self, event: Event, handle: u64, status: Status, target: &str, data: &[u8]) {
        let callback = match event {
            Event::Load => self.on_load,
            Event::Unload => self.on_unload,
            _ => self.dispatch,
        };
        if let Some(callback) = callback {
            let request = Request {
                handle,
                event: event as u32,
                status: status as u32,
                target: view(target.as_bytes()),
                data: view(data),
            };
            unsafe { callback(self.context, &request) };
        }
    }
}

// 原生库会保留 HostApi。弱引用允许已退役实例安全忽略迟到的回调。
unsafe fn active(context: *mut c_void) -> Option<Arc<Instance>> {
    let weak = unsafe { context.cast::<Weak<Instance>>().as_ref() }?;
    weak.upgrade()
}

unsafe extern "C" fn push_frame(context: *mut c_void, raw: *const cm_abi::CanvasFrame) {
    let Some(instance) = (unsafe { active(context) }) else {
        return;
    };
    let Some(region) = &instance.canvas else {
        return;
    };
    if instance.closed.load(std::sync::atomic::Ordering::Acquire)
        || raw.is_null()
        || !raw.is_aligned()
    {
        return;
    }
    if let Some(frame) = unsafe { crate::ui::Frame::copy(&*raw) } {
        region.publish(frame);
    }
}

unsafe extern "C" fn complete(context: *mut c_void, handle: u64, status: u32, data: Bytes) {
    let Some(instance) = (unsafe { active(context) }) else {
        return;
    };
    if status == Status::Failed as u32
        && data.len == cm_abi::PANIC_REPORT.len()
        && unsafe { copy(data, cm_abi::PANIC_REPORT.len()) }.as_deref()
            == Some(cm_abi::PANIC_REPORT)
    {
        instance.panic();
        return;
    }
    let result = match Status::try_from(status) {
        Ok(Status::Ok) => {
            unsafe { copy(data, loader::MAX_RESOURCE as usize) }.ok_or(DispatchError::InvalidReply)
        }
        Ok(status) => Err(DispatchError::Mod(status)),
        Err(_) => Err(DispatchError::InvalidReply),
    };
    if !instance.finish(handle, result) {
        tracing::debug!(handle, "late or duplicate completion ignored");
    }
}

unsafe extern "C" fn request(context: *mut c_void, raw: *const Request) {
    let Some(instance) = (unsafe { active(context) }) else {
        return;
    };
    if raw.is_null() || !raw.is_aligned() {
        return;
    }
    let request = unsafe { raw.read() };
    let target = unsafe { copy(request.target, 256) };
    if instance.callbacks.get().is_none() {
        let mut registration = instance.registration.lock().unwrap();
        if registration.is_some()
            || request.event != Event::Service as u32
            || target.as_deref() != Some(b"cm/register")
        {
            *registration = Some(Err(
                "registration: expected one cm/register call during entry".into(),
            ));
            return;
        }
        *registration = Some(
            unsafe { copy(request.data, loader::MAX_MANIFEST as usize) }
                .and_then(|data| serde_json::from_slice(&data).ok())
                .ok_or_else(|| "registration: invalid or oversized contribution list".into()),
        );
        return;
    }
    let data = unsafe { copy(request.data, loader::MAX_RESOURCE as usize) };
    let (delay, status, result) = match (Event::try_from(request.event), target.as_deref(), data) {
        (Ok(Event::Service), Some(b"cm/background"), Some(bytes)) => {
            (Duration::ZERO, Status::Ok, bytes)
        }
        (Ok(Event::Service), Some(b"cm/timer"), Some(bytes)) if bytes.len() == 8 => {
            let ms = u64::from_le_bytes(bytes.try_into().expect("eight bytes"));
            if !(1..=86_400_000).contains(&ms) {
                (Duration::ZERO, Status::InvalidArgument, Vec::new())
            } else {
                #[cfg(feature = "mod-host-prototype")]
                if let Some(tx) = super::TIMERS.get() {
                    let handle = request.handle;
                    let owner = instance.context.id.clone();
                    instance.respond(handle, async move {
                        let (complete, rx) = tokio::sync::oneshot::channel();
                        let task = super::WorkerTimer {
                            owner,
                            handle,
                            millis: ms,
                            complete,
                        };
                        if tx.try_send(task).is_ok()
                            && matches!(
                                tokio::time::timeout(Duration::from_millis(ms + 4000), rx).await,
                                Ok(Ok(()))
                            )
                        {
                            (Status::Ok, Vec::new())
                        } else {
                            (Status::Failed, Vec::new())
                        }
                    });
                    return;
                }
                (Duration::from_millis(ms), Status::Ok, Vec::new())
            }
        }
        (Ok(Event::Service), Some(name), Some(bytes)) => {
            let name = std::str::from_utf8(name).unwrap_or_default();
            if let Some(file) = name.strip_prefix("cm/state/write/") {
                instance.write_state(request.handle, file.to_owned(), bytes);
                return;
            }
            if let Some((provider, target)) = instance.services.get(name)
                && let Some(provider) = provider.upgrade()
            {
                let target = target.clone();
                instance.respond(request.handle, async move {
                    match provider.submit(
                        None,
                        Event::Service,
                        target,
                        bytes,
                        Duration::from_secs(30),
                    ) {
                        Ok(request) => match request.await {
                            Ok(data) => (Status::Ok, data),
                            Err(_) => (Status::Failed, vec![]),
                        },
                        Err(_) => (Status::Unavailable, vec![]),
                    }
                });
                return;
            }
            (Duration::ZERO, Status::Unavailable, vec![])
        }
        _ => (Duration::ZERO, Status::InvalidArgument, Vec::new()),
    };
    instance.schedule(request.handle, delay, status, result);
}

fn verify_registration(expected: &[Contribution], actual: Vec<Contribution>) -> Result<(), String> {
    if actual.len() > 128 {
        return Err("registration: too many contributions".into());
    }
    let mut differences = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for item in &actual {
        if !seen.insert(&item.id)
            || item.capability != crate::ext::point(&item.kind).capability
            || !expected.contains(item)
        {
            differences.push(format!(
                "unexpected or duplicate {:?} ({:?})",
                item.id, item.resource
            ));
        }
    }
    for item in expected {
        if !actual.contains(item) {
            differences.push(format!("missing {:?} ({:?})", item.id, item.resource));
        }
    }
    if differences.is_empty() {
        return Ok(());
    }
    Err(format!("registration: {}", differences.join(", ")))
}

pub(super) fn initialize(
    mut context: crate::crash::Context,
    home: &Path,
    mut candidate: loader::Candidate,
    config: &[u8],
    state_dir: Option<&Path>,
    lease: Option<Arc<state::Guard>>,
    services: super::worker::Services,
) -> Result<Arc<Instance>, LoadError> {
    candidate
        .materialize()
        .map_err(|msg| LoadError::input("input_drift", &candidate.manifest.id, &msg))?;
    let manifest = &candidate.manifest;
    let id = &manifest.id;
    let entry = context
        .call("library_init", || candidate.entry(home))
        .map_err(|msg| LoadError::input("native_load", id, &msg))?;
    context.register(entry as usize);
    let instance = Instance::new(
        context,
        &manifest.contributions,
        manifest.reentrant,
        lease,
        services,
        state_dir,
    );
    let host = Box::leak(Box::new(HostApi {
        abi_major: cm_abi::ABI_MAJOR,
        abi_minor: cm_abi::ABI_MINOR,
        struct_size: size_of::<HostApi>() as u32,
        context: Box::into_raw(Box::new(Arc::downgrade(&instance))).cast(),
        complete: Some(complete),
        request: Some(request),
        push_frame: instance.canvas.as_ref().map(|_| push_frame as _),
    }));
    let resources: Vec<_> = manifest
        .resources
        .iter()
        .map(|resource| Resource {
            name: view(resource.path.as_bytes()),
            data: view(&candidate.files[&resource.path]),
        })
        .collect();
    let state_dir = state_dir.map(loader::dl::encode_path).unwrap_or_default();
    let init = Init {
        struct_size: size_of::<Init>() as u32,
        state_dir: view(&state_dir),
        config: view(config),
        resources: resources.as_ptr(),
        resource_count: resources.len(),
    };
    let mut table = std::ptr::null();
    let status = instance
        .context
        .call("cm_mod_entry", || unsafe { entry(host, &init, &mut table) });
    let failed = |message: String| LoadError::new("registration", true, &message).owner(id, None);
    if status != Status::Ok as u32 {
        let mut error = failed(format!("cm_mod_entry: status {status}"));
        error.native_status = Some(status);
        return Err(error);
    }
    let callbacks = unsafe { Callbacks::read(table) }.map_err(failed)?;
    let mut registration = instance.registration.lock().unwrap();
    let actual = registration
        .take()
        .unwrap_or_else(|| Ok(Vec::new()))
        .map_err(failed)?;
    verify_registration(&manifest.contributions, actual).map_err(failed)?;
    instance
        .callbacks
        .set(callbacks)
        .map_err(|_| failed("instance initialized twice".into()))?;
    drop(registration);
    Ok(instance)
}
