// SPDX-License-Identifier: Apache-2.0

//! 由测试手动推进事件与虚拟时钟，所有进出请求都走真实 ABI。
use crate::{
    Event, Result, Status, Value, abi,
    host::{bytes, view},
    json,
};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    pub status: Status,
    pub data: Vec<u8>,
}

impl Completion {
    pub fn result(&self) -> Result<Value> {
        if self.status != Status::Ok {
            return Err(self.status);
        }
        serde_json::from_slice(&self.data).map_err(|_| Status::Failed)
    }
}

#[derive(Default)]
struct State {
    frame: Option<String>,
    declarations: Vec<Value>,
    requests: BTreeMap<u64, (String, Vec<u8>)>,
    results: BTreeMap<u64, Completion>,
}

// 用编号隔离并发单测。测试结束后，迟到的回调找不到相应的宿主。
static HOSTS: LazyLock<Mutex<BTreeMap<usize, Arc<Mutex<State>>>>> = LazyLock::new(Default::default);

unsafe extern "C" fn frame(ctx: *mut c_void, raw: *const abi::CanvasFrame) {
    if let Some(state) = HOSTS.lock().unwrap().get(&(ctx as usize)) {
        let frame = unsafe { &*raw };
        let cells = unsafe { std::slice::from_raw_parts(frame.cells, frame.cell_count) };
        let mut text = String::new();
        for cell in cells {
            if cell.glyph.len > 0 {
                let bytes = unsafe { std::slice::from_raw_parts(cell.glyph.data, cell.glyph.len) };
                text.push_str(&String::from_utf8_lossy(bytes));
            }
        }
        state.lock().unwrap().frame = Some(text);
    }
}

unsafe extern "C" fn complete(ctx: *mut c_void, id: u64, status: u32, data: abi::Bytes) {
    if let Some(state) = HOSTS.lock().unwrap().get(&(ctx as usize)) {
        let response = Completion {
            status: Status::try_from(status).unwrap_or(Status::Failed),
            data: unsafe { bytes(data) }.unwrap_or_default().to_vec(),
        };
        state.lock().unwrap().results.entry(id).or_insert(response);
    }
}

unsafe extern "C" fn request(ctx: *mut c_void, raw: *const abi::Request) {
    let r = unsafe { &*raw };
    let target =
        String::from_utf8_lossy(unsafe { bytes(r.target) }.unwrap_or_default()).into_owned();
    let data = unsafe { bytes(r.data) }.unwrap_or_default();
    if let Some(state) = HOSTS.lock().unwrap().get(&(ctx as usize)) {
        let mut state = state.lock().unwrap();
        if target == "cm/register" {
            state.declarations = serde_json::from_slice(data).unwrap_or_default();
        } else {
            state.requests.insert(r.handle, (target, data.to_owned()));
        }
    }
}

pub struct MockHost {
    key: usize,
    state: Arc<Mutex<State>>,
    api: abi::ModApi,
    next: std::cell::Cell<u64>,
}

impl Default for MockHost {
    fn default() -> Self {
        Self::new()
    }
}

impl MockHost {
    pub fn new() -> Self {
        Self::with_config(json!({}))
    }

    pub fn with_config(config: Value) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(Mutex::new(State::default()));
        HOSTS.lock().unwrap().insert(key, state.clone());
        let host = abi::HostApi {
            abi_major: abi::ABI_MAJOR,
            abi_minor: abi::ABI_MINOR,
            struct_size: size_of::<abi::HostApi>() as u32,
            context: key as *mut _,
            request: Some(request),
            complete: Some(complete),
            push_frame: Some(frame),
        };
        let data = config.to_string();
        let init = abi::Init {
            struct_size: size_of::<abi::Init>() as u32,
            state_dir: view(&[]),
            config: view(data.as_bytes()),
            resources: std::ptr::null(),
            resource_count: 0,
        };
        let mut api = std::ptr::null();
        let status = unsafe { abi::cm_mod_entry(&host, &init, &mut api) };
        if status != Status::Ok as u32 || api.is_null() {
            HOSTS.lock().unwrap().remove(&key);
            panic!("cm_mod_entry failed: {status}");
        }
        Self {
            key,
            state,
            api: unsafe { *api },
            next: 1.into(),
        }
    }

    pub fn declarations(&self) -> Vec<Value> {
        self.state.lock().unwrap().declarations.clone()
    }

    pub fn last_frame(&self) -> Option<String> {
        self.state.lock().unwrap().frame.clone()
    }

    pub fn completion(&self, handle: u64) -> Option<Completion> {
        self.state.lock().unwrap().results.get(&handle).cloned()
    }

    pub fn requests(&self) -> BTreeMap<u64, (String, Vec<u8>)> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn send(&self, handle: u64, event: Event, target: &str, data: &[u8]) {
        use abi::Event as E;
        let wire = match event {
            Event::Cancel => E::Cancel,
            Event::Complete(_) => E::Complete,
            Event::Load => E::Load,
            Event::Unload => E::Unload,
            Event::Service(_) => E::Service,
            Event::Canvas => E::Canvas,
            Event::Mouse => E::Mouse,
            Event::Paste => E::Paste,
            Event::Clipboard => E::Clipboard,
        };
        let status = if let Event::Complete(s) = event {
            self.state.lock().unwrap().requests.remove(&handle);
            s
        } else {
            Status::Ok
        };
        let target = if let Event::Service(ref name) = event {
            name.as_str()
        } else {
            target
        };
        let raw = abi::Request {
            handle,
            event: wire as u32,
            status: status as u32,
            target: view(target.as_bytes()),
            data: view(data),
        };
        let callback = match wire {
            E::Load => self.api.on_load,
            E::Unload => self.api.on_unload,
            _ => self.api.dispatch,
        };
        unsafe { callback.unwrap()(self.api.context, &raw) }
    }

    pub fn start(&self, event: Event, target: &str, data: Value) -> u64 {
        let handle = self.next.get();
        self.next.set(handle + 1);
        self.send(handle, event, target, data.to_string().as_bytes());
        handle
    }
    pub fn cancel(&self, id: u64) {
        self.send(id, Event::Cancel, "", &[])
    }

    pub fn timeout(&self, id: u64) {
        self.state
            .lock()
            .unwrap()
            .results
            .entry(id)
            .or_insert(Completion {
                status: Status::Cancelled,
                data: vec![],
            });
        self.cancel(id);
    }

    pub fn call(&self, target: &str, data: Value) -> Result<Value> {
        let id = self.start(Event::Service(target.into()), "", data);
        self.completion(id).ok_or(Status::Unavailable)?.result()
    }
    pub fn call_tool(&self, tool: &str, args: Value) -> Result<Value> {
        let items = self.declarations();
        let item = items
            .iter()
            .find(|d| d["kind"] == "tool" && d["resource"] == tool)
            .ok_or(Status::Unavailable)?;
        self.call(
            item["id"].as_str().unwrap(),
            json!({"phase":"call","tool":tool,"arguments":args}),
        )
    }
    pub fn submit_input(&self, input: &str) -> Result<String> {
        let mut text = input.to_owned();
        for item in self
            .declarations()
            .iter()
            .filter(|d| d["kind"] == "input_rewrite")
        {
            let patch=self.call(item["id"].as_str().unwrap(),json!({"text":text,"kind":"user","phase":"final","point":"input.submit","resource":"input.submit","id":{},"tool":null}))?;
            if let Some(rewrite) = patch["text"].as_str() {
                text = rewrite.to_owned();
            }
        }
        Ok(text)
    }
}

impl Drop for MockHost {
    fn drop(&mut self) {
        let h = self.start(Event::Unload, "", Value::Null);
        if self.completion(h).is_none() {
            self.cancel(h);
        }
        HOSTS.lock().unwrap().remove(&self.key);
    }
}
