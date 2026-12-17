// SPDX-License-Identifier: Apache-2.0

use crate::{Result, Status, Value, abi, catch, json};
use futures_channel::oneshot;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Poll, Wake, Waker};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Load,
    Unload,
    Service(String),
    Canvas,
    Mouse,
    Paste,
    Clipboard,
    Cancel,
    Complete(Status),
}

impl Event {
    fn decode(r: &abi::Request, target: String) -> Result<Self> {
        Ok(
            match abi::Event::try_from(r.event).map_err(|_| Status::InvalidArgument)? {
                abi::Event::Load => Self::Load,
                abi::Event::Unload => Self::Unload,
                abi::Event::Service => Self::Service(target),
                abi::Event::Canvas => Self::Canvas,
                abi::Event::Mouse => Self::Mouse,
                abi::Event::Paste => Self::Paste,
                abi::Event::Clipboard => Self::Clipboard,
                abi::Event::Cancel => Self::Cancel,
                abi::Event::Complete => {
                    Self::Complete(Status::try_from(r.status).map_err(|_| Status::InvalidArgument)?)
                }
            },
        )
    }
}

type Response = Result<Vec<u8>>;
type Work = Pin<Box<dyn Future<Output = Result<Value>> + Send>>;

#[doc(hidden)]
pub struct Handler {
    pub declaration: fn() -> Value,
    pub call: fn(Context, Value) -> Work,
}

pub struct Context {
    instance: Arc<Instance>,
    pub handle: u64,
    pub event: Event,
}

impl Context {
    pub(crate) fn frame(&self, frame: &abi::CanvasFrame) -> Result<()> {
        let host = &self.instance.host;
        let push = host.push_frame.ok_or(Status::Unavailable)?;
        unsafe { push(host.context as *mut c_void, frame) }
        Ok(())
    }

    pub fn config<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_value(self.instance.config.clone()).map_err(|_| Status::InvalidArgument)
    }

    pub fn resource(&self, name: &str) -> Option<&[u8]> {
        self.instance.resources.get(name).map(Vec::as_slice)
    }

    pub fn state_dir(&self) -> Option<&std::path::Path> {
        self.instance.state_dir.as_deref()
    }

    pub fn cancelled(&self) -> bool {
        !self
            .instance
            .running
            .lock()
            .unwrap()
            .contains_key(&self.handle)
    }

    pub async fn service<T: DeserializeOwned>(
        &self,
        target: &str,
        data: impl serde::Serialize,
    ) -> Result<T> {
        let data = serde_json::to_vec(&data).map_err(|_| Status::InvalidArgument)?;
        let reply = self.request(target, &data).await?;
        serde_json::from_slice(&reply).map_err(|_| Status::Failed)
    }

    pub async fn sleep(&self, duration: std::time::Duration) -> Result<()> {
        let ms = u64::try_from(duration.as_millis()).map_err(|_| Status::InvalidArgument)?;
        self.request("cm/timer", &ms.to_le_bytes()).await.map(drop)
    }

    pub async fn background(&self) -> Result<()> {
        self.request("cm/background", &[]).await.map(drop)
    }

    pub async fn write_state(&self, file: &str, data: impl serde::Serialize) -> Result<()> {
        let bytes = serde_json::to_vec(&data).map_err(|_| Status::InvalidArgument)?;
        self.request(&format!("cm/state/write/{file}"), &bytes)
            .await
            .map(drop)
    }

    pub async fn request(&self, target: &str, bytes: &[u8]) -> Response {
        let instance = &self.instance;
        let id = instance
            .next
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Status::Failed)?;
        let (tx, rx) = oneshot::channel();
        {
            let running = instance.running.lock().unwrap();
            if !running.contains_key(&self.handle) {
                return Err(Status::Cancelled);
            }
            instance
                .pending
                .lock()
                .unwrap()
                .insert(id, (self.handle, tx));
        }
        instance.send(id, target, bytes);
        rx.await.unwrap_or(Err(Status::Cancelled))
    }
}

struct Host {
    context: usize,
    push_frame: abi::PushFrameFn,
    complete: abi::CompleteFn,
    request: abi::DispatchFn,
}

type Slot = Mutex<Option<Arc<Instance>>>;
type Replies = BTreeMap<u64, (u64, oneshot::Sender<Response>)>;
struct Instance {
    host: Host,
    slot: &'static Slot,
    handlers: Vec<(Value, Handler)>,
    config: Value,
    resources: BTreeMap<String, Vec<u8>>,
    state_dir: Option<std::path::PathBuf>,
    next: AtomicU64,
    pending: Mutex<Replies>,
    running: Mutex<BTreeMap<u64, Arc<Task>>>,
}

struct Task {
    instance: Weak<Instance>,
    handle: u64,
    unload: bool,
    scheduled: AtomicUsize,
    work: Mutex<Option<Work>>,
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        // 唤醒可能发生在 poll 内部，合并同时到达的唤醒，绝不递归 poll 同一 future。
        if self.scheduled.fetch_add(1, Ordering::AcqRel) != 0 {
            return;
        }
        loop {
            let mut slot = self.work.lock().unwrap();
            let Some(work) = slot.as_mut() else { return };
            let waker = Waker::from(self.clone());
            let polled = catch(|| {
                work.as_mut()
                    .poll(&mut std::task::Context::from_waker(&waker))
            });
            if !matches!(polled, Some(Poll::Pending)) {
                let finished = slot.take();
                drop(slot);
                let data = catch(|| {
                    drop(finished);
                    match polled? {
                        Poll::Ready(Ok(value)) => {
                            Some((Status::Ok, serde_json::to_vec(&value).ok()?))
                        }
                        Poll::Ready(Err(s)) => Some((s, vec![])),
                        Poll::Pending => unreachable!(),
                    }
                })
                .flatten()
                .unwrap_or_else(|| (Status::Failed, abi::PANIC_REPORT.to_vec()));
                if let Some(instance) = self.instance.upgrade() {
                    instance.finish(self.handle, data.0, &data.1);
                }
                return;
            }
            drop(slot);
            if self.scheduled.fetch_sub(1, Ordering::AcqRel) == 1 {
                return;
            }
        }
    }
}

pub(crate) fn view(v: &[u8]) -> abi::Bytes {
    abi::Bytes {
        data: v.as_ptr(),
        len: v.len(),
    }
}

// 调用者保证非空指针可读，借用在回调返回前结束。
pub(crate) unsafe fn bytes<'a>(v: abi::Bytes) -> Result<&'a [u8]> {
    if v.len == 0 {
        return Ok(&[]);
    }
    if v.data.is_null() || v.len as u64 > abi::MAX_RESOURCE_BYTES {
        return Err(Status::InvalidArgument);
    }
    Ok(unsafe { std::slice::from_raw_parts(v.data, v.len) })
}

impl Instance {
    fn send(&self, handle: u64, name: &str, data: &[u8]) {
        let r = abi::Request {
            handle,
            event: abi::Event::Service as u32,
            status: Status::Ok as u32,
            target: view(name.as_bytes()),
            data: view(data),
        };
        unsafe { (self.host.request.unwrap())(self.host.context as *mut _, &r) }
    }

    fn complete(&self, handle: u64, status: Status, data: &[u8]) {
        unsafe {
            (self.host.complete.unwrap())(
                self.host.context as *mut _,
                handle,
                status as u32,
                view(data),
            )
        }
    }

    fn finish(&self, handle: u64, status: Status, data: &[u8]) {
        let task = self.running.lock().unwrap().remove(&handle);
        let Some(task) = task else { return };
        if task.unload {
            self.slot.lock().unwrap().take();
        }
        let work = task.work.lock().unwrap().take();
        let dropped = catch(|| drop(work));
        self.pending
            .lock()
            .unwrap()
            .retain(|_, (owner, _)| *owner != handle);
        if dropped.is_none() {
            self.complete(handle, Status::Failed, abi::PANIC_REPORT);
        } else {
            self.complete(handle, status, data);
        }
    }
    fn dispatch(
        self: &Arc<Self>,
        handle: u64,
        event: Event,
        target: &str,
        bytes: &[u8],
    ) -> Result<()> {
        match event {
            Event::Cancel => {
                self.finish(handle, Status::Cancelled, &[]);
                return Ok(());
            }
            Event::Complete(status) => {
                let reply = self.pending.lock().unwrap().remove(&handle);
                if let Some((_, sender)) = reply {
                    let _ = sender.send(if status == Status::Ok {
                        Ok(bytes.to_vec())
                    } else {
                        Err(status)
                    });
                }
                return Ok(());
            }
            _ => {}
        }
        let lifecycle = matches!(event, Event::Load | Event::Unload);
        let args: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(bytes).map_err(|_| Status::InvalidArgument)?
        };
        let target = target.rsplit('/').next().unwrap_or_default().to_owned();
        let instance = self.clone();
        let unload = event == Event::Unload;
        if unload {
            let pending: Vec<_> = self.running.lock().unwrap().keys().copied().collect();
            for old in pending {
                self.finish(old, Status::Cancelled, &[]);
            }
        }
        let work = Box::pin(async move {
            let mut output = None;
            for (entry, handler) in &instance.handlers {
                let matches = if lifecycle {
                    entry["kind"] == "lifecycle"
                } else {
                    entry["id"] == target
                };
                if !matches {
                    continue;
                }
                let cx = Context {
                    instance: instance.clone(),
                    handle,
                    event: event.clone(),
                };
                let args = if entry["kind"] == "tool" {
                    args.get("arguments").ok_or(Status::InvalidArgument)?
                } else {
                    &args
                };
                output = Some((handler.call)(cx, args.clone()).await?);
            }
            if lifecycle {
                Ok(Value::Null)
            } else {
                output.ok_or(Status::Unavailable)
            }
        });
        let task = Arc::new(Task {
            instance: Arc::downgrade(self),
            handle,
            unload,
            scheduled: AtomicUsize::new(0),
            work: Mutex::new(Some(work)),
        });
        self.running.lock().unwrap().insert(handle, task.clone());
        task.wake();
        Ok(())
    }
}

unsafe extern "C" fn dispatch(raw: *mut c_void, r: *const abi::Request) {
    let Some(r) = (unsafe { r.as_ref() }) else {
        return;
    };
    let slot = unsafe { &*raw.cast::<Slot>() };
    let Some(instance) = slot.lock().unwrap().clone() else {
        return;
    };
    match catch(|| {
        let target = std::str::from_utf8(unsafe { bytes(r.target)? })
            .map_err(|_| Status::InvalidArgument)?;
        let event = Event::decode(r, target.to_owned())?;
        instance.dispatch(r.handle, event, target, unsafe { bytes(r.data)? })
    }) {
        Some(Ok(())) => {}
        Some(Err(status)) => instance.complete(r.handle, status, &[]),
        None => instance.complete(r.handle, Status::Failed, abi::PANIC_REPORT),
    }
}

/// # Safety
/// 由导出入口调用。宿主须提供可读表头、初始化数据和可写的输出指针。回调目标在实例存活期间有效。
#[doc(hidden)]
pub unsafe fn enter(
    host: *const abi::HostApi,
    init: *const abi::Init,
    out: *mut *const abi::ModApi,
    handlers: fn() -> Vec<Handler>,
) -> u32 {
    if !host.is_aligned() || !init.is_aligned() || !out.is_aligned() {
        return Status::InvalidArgument as u32;
    }
    let Some(header) = (unsafe { host.cast::<abi::ApiHeader>().as_ref() }) else {
        return Status::InvalidArgument as u32;
    };
    if header.abi_major != abi::ABI_MAJOR
        || !abi::field_available(
            header.struct_size,
            std::mem::offset_of!(abi::HostApi, request),
            size_of::<abi::DispatchFn>(),
        )
        || out.is_null()
        || init.is_null()
        || (unsafe { (*init).struct_size } as usize) < size_of::<abi::Init>()
    {
        return Status::InvalidArgument as u32;
    }
    let host = unsafe {
        Host {
            context: (*host).context as usize,
            push_frame: if abi::field_available(
                header.struct_size,
                std::mem::offset_of!(abi::HostApi, push_frame),
                size_of::<abi::PushFrameFn>(),
            ) {
                (*host).push_frame
            } else {
                None
            },
            complete: (*host).complete,
            request: (*host).request,
        }
    };
    if host.complete.is_none() || host.request.is_none() {
        return Status::InvalidArgument as u32;
    }
    let init = unsafe { &*init };
    let fail = host.complete.unwrap();
    let context = host.context;
    match catch(|| -> Result<()> {
        let mut resources = BTreeMap::new();
        if init.resource_count != 0 {
            if init.resources.is_null()
                || !init.resources.is_aligned()
                || init.resource_count > abi::MAX_RESOURCES
            {
                return Err(Status::InvalidArgument);
            }
            for r in unsafe { std::slice::from_raw_parts(init.resources, init.resource_count) } {
                let name = std::str::from_utf8(unsafe { bytes(r.name)? })
                    .map_err(|_| Status::InvalidArgument)?;
                resources.insert(name.into(), unsafe { bytes(r.data)? }.to_vec());
            }
        }
        let raw = unsafe { bytes(init.config)? };
        let config = if raw.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(raw).map_err(|_| Status::InvalidArgument)?
        };
        let state_dir = crate::fs::sys::decode(unsafe { bytes(init.state_dir)? })?;
        let handlers: Vec<_> = handlers()
            .into_iter()
            .map(|h| ((h.declaration)(), h))
            .collect();
        let declaration = crate::registration(handlers.iter().map(|(v, _)| v.clone()));
        // ABI v1 无析构回调。只保留表和空槽位，卸载完成即释放配置、资源和处理器。
        let slot: &Slot = Box::leak(Box::new(Mutex::new(None)));
        let instance = Arc::new(Instance {
            host,
            slot,
            handlers,
            config,
            resources,
            state_dir,
            next: AtomicU64::new(2),
            pending: Mutex::default(),
            running: Mutex::default(),
        });
        instance.send(1, "cm/register", &declaration);
        *slot.lock().unwrap() = Some(instance);
        let api = abi::ModApi {
            abi_major: abi::ABI_MAJOR,
            abi_minor: abi::ABI_MINOR,
            struct_size: size_of::<abi::ModApi>() as u32,
            context: std::ptr::from_ref(slot).cast_mut().cast(),
            dispatch: Some(dispatch),
            on_load: Some(dispatch),
            on_unload: Some(dispatch),
        };
        unsafe {
            *out = Box::into_raw(Box::new(api));
        }
        Ok(())
    }) {
        Some(Ok(())) => Status::Ok as u32,
        Some(Err(status)) => status as u32,
        None => {
            unsafe {
                fail(
                    context as *mut _,
                    0,
                    Status::Failed as u32,
                    view(abi::PANIC_REPORT),
                )
            };
            Status::Failed as u32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_incomplete_headers_and_views_before_dereferencing() {
        #[repr(align(8))]
        struct Header(abi::ApiHeader);
        let mut header = Header(abi::ApiHeader {
            abi_major: abi::ABI_MAJOR,
            abi_minor: abi::ABI_MINOR,
            struct_size: size_of::<abi::ApiHeader>() as u32,
        });
        let mut out = std::ptr::null();
        let init = abi::Init {
            struct_size: size_of::<abi::Init>() as u32,
            state_dir: view(&[]),
            config: view(&[]),
            resources: std::ptr::null(),
            resource_count: 0,
        };
        assert_eq!(
            unsafe {
                enter(
                    std::ptr::from_ref(&header.0).cast(),
                    &init,
                    &mut out,
                    Vec::new,
                )
            },
            Status::InvalidArgument as u32
        );
        header.0.abi_major = abi::ABI_MAJOR - 1;
        header.0.struct_size = size_of::<abi::HostApi>() as u32;
        assert_eq!(
            unsafe {
                enter(
                    std::ptr::from_ref(&header.0).cast(),
                    &init,
                    &mut out,
                    Vec::new,
                )
            },
            Status::InvalidArgument as u32
        );
        assert!(out.is_null());
        let invalid = abi::Bytes {
            data: std::ptr::null(),
            len: 1,
        };
        assert_eq!(unsafe { bytes(invalid) }, Err(Status::InvalidArgument));
        let invalid = abi::Bytes {
            data: std::ptr::dangling(),
            len: abi::MAX_RESOURCE_BYTES as usize + 1,
        };
        assert_eq!(unsafe { bytes(invalid) }, Err(Status::InvalidArgument));
        let mut r = abi::Request {
            event: 0,
            status: 0,
            handle: 1,
            data: view(&[]),
            target: view(&[]),
        };
        assert!(Event::decode(&r, String::new()).is_err());
        r.event = abi::Event::Complete as u32;
        r.status = u32::MAX;
        assert!(Event::decode(&r, String::new()).is_err());
    }
}
