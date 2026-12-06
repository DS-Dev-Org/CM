//! Shared implementation of the two independent native acceptance Mods.
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cm_sdk::{Host, Init, Mod, Request, v22};
use v22::Handle;

pub struct Fixture {
    host: Host,
    owner: &'static str,
    mode: String,
    pending: BTreeMap<Handle, Arc<Pending>>,
    previous: Option<(Handle, Handle, Handle)>,
}
struct Pending {
    cancelled: AtomicBool,
    changed: Condvar,
    lock: Mutex<()>,
}
struct DispatchReturn {
    owner: &'static str,
    request: Handle,
}
impl Drop for DispatchReturn {
    fn drop(&mut self) {
        record(
            self.owner,
            "dispatch-return",
            &format!(",\"request\":{:?}", handle(self.request)),
        );
    }
}

fn handle(handle: Handle) -> String {
    format!(
        "{:x}:{:x}:{:x}",
        handle.epoch, handle.slot, handle.generation
    )
}

fn parse_handle(text: &str) -> Option<Handle> {
    let values = text
        .split(':')
        .map(|part| u64::from_str_radix(part, 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if values.len() != 3 {
        return None;
    }
    Some(Handle {
        epoch: values[0],
        slot: values[1].try_into().ok()?,
        generation: values[2].try_into().ok()?,
    })
}

pub fn record(owner: &str, event: &str, fields: &str) {
    if let Ok(path) = std::env::var("CM_RUNTIME_EVENTS") {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("fixture event file");
        // Format first so concurrent Mod callbacks append each record in one write.
        let line = format!("{{\"owner\":{owner:?},\"event\":{event:?}{fields}}}\n");
        file.write_all(line.as_bytes())
            .expect("fixture event write");
    }
}

fn code(result: Result<(), cm_sdk::Error>) -> u32 {
    result.err().map_or(0, |error| error.code)
}

#[cfg(unix)]
fn state_output(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(windows)]
fn state_output(path: &Path) -> std::io::Result<File> {
    use std::ffi::c_void;
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit_handle: i32,
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetFileSecurityW(
            name: *const u16,
            requested: u32,
            descriptor: *mut c_void,
            size: u32,
            required: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const SecurityAttributes,
            disposition: u32,
            attributes: u32,
            template: *mut c_void,
        ) -> *mut c_void;
    }
    const OWNER_AND_DACL: u32 = 0x0000_0005;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (parent, name) = (wide(parent), wide(path));
    // CM has already allocated and checked the protected, owner-only state directory.
    let mut descriptor = [0_u32; 1024];
    let mut required = 0;
    let security = SecurityAttributes {
        length: std::mem::size_of::<SecurityAttributes>() as u32,
        descriptor: descriptor.as_mut_ptr().cast(),
        inherit_handle: 0,
    };
    // SAFETY: both names are NUL-terminated and the descriptor is aligned and lives through CreateFileW.
    unsafe {
        if GetFileSecurityW(
            parent.as_ptr(),
            OWNER_AND_DACL,
            security.descriptor,
            std::mem::size_of_val(&descriptor) as u32,
            &mut required,
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            &security,
            CREATE_ALWAYS,
            OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        );
        if handle as isize == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(handle))
    }
}

impl Fixture {
    fn file_state(&self, request: &Request) -> Result<Option<String>, String> {
        let Some(version) = option_env!("CM_FILE_STATE_VERSION") else {
            return Ok(None);
        };
        if self.owner != "example-tool" || request.event != v22::TOOL_CALL {
            return Ok(None);
        }
        let root =
            std::env::var_os("CM_MOD_STATE_ROOT").ok_or("missing managed file state root")?;
        let path = std::path::PathBuf::from(root)
            .join(self.owner)
            .join("fixture-state")
            .join(version)
            .join("值 value.json");
        let before = match std::fs::read_to_string(&path) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.to_string()),
        };
        let operation = std::env::var("CM_FILE_STATE_ACTION").unwrap_or_else(|_| "read".into());
        let value = if operation == "write" {
            let value =
                std::env::var("CM_FILE_STATE_VALUE").map_err(|_| "missing fixture state value")?;
            let value = format!("v{version}:{value}");
            let mut file = state_output(&path).map_err(|error| error.to_string())?;
            file.write_all(value.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|error| error.to_string())?;
            if let Ok(bytes) = std::env::var("CM_FILE_STATE_BLOB_BYTES") {
                let bytes: usize = bytes.parse().map_err(|_| "invalid fixture blob size")?;
                if bytes > 64 * 1024 * 1024 {
                    return Err("fixture blob exceeds 64 MiB".into());
                }
                let mut blob = state_output(&path.with_file_name("bounded-blob"))
                    .map_err(|error| error.to_string())?;
                let block = [0x5a_u8; 64 * 1024];
                let mut remaining = bytes;
                while remaining > 0 {
                    let length = remaining.min(block.len());
                    blob.write_all(&block[..length])
                        .map_err(|error| error.to_string())?;
                    remaining -= length;
                }
                blob.sync_all().map_err(|error| error.to_string())?;
            }
            value
        } else if operation == "read" && before.starts_with(&format!("v{version}:")) {
            before.clone()
        } else {
            return Err("fixture state version or operation differs".into());
        };
        record(
            self.owner,
            "file-state",
            &format!(
                ",\"version\":{version:?},\"build\":{:?},\"operation\":{operation:?},\"before\":{before:?},\"value\":{value:?},\"request\":{:?},\"call\":{:?}",
                option_env!("CM_FILE_STATE_BUILD").unwrap_or("normal"),
                handle(request.handle),
                request.call_id,
            ),
        );
        Ok(Some(value))
    }

    pub fn new(owner: &'static str, init: Init) -> Result<Self, String> {
        record(
            owner,
            "init",
            &format!(
                ",\"config_bytes\":{},\"resources\":{}",
                init.config.len(),
                init.resources.len()
            ),
        );
        Ok(Self {
            host: init.host,
            owner,
            mode: std::env::var("CM_RUNTIME_MODE").unwrap_or_default(),
            pending: BTreeMap::new(),
            previous: None,
        })
    }

    fn count(&self, request: Handle, scope: Handle) -> Result<u64, String> {
        if scope == Handle::NONE {
            return Ok(0);
        }
        let previous = match self.host.state(request, scope, "calls") {
            Ok(value) => String::from_utf8(value)
                .map_err(|error| error.to_string())?
                .parse::<u64>()
                .map_err(|error| error.to_string())?,
            Err(error) if error.code == v22::NOT_FOUND => 0,
            Err(error) => return Err(format!("state_get: {error:?}")),
        };
        self.host
            .set_state(
                request,
                scope,
                "calls",
                (previous + 1).to_string().as_bytes(),
            )
            .map_err(|error| format!("state_set: {error:?}"))?;
        Ok(previous)
    }

    fn probes(&mut self, request: &Request) -> Result<(), String> {
        let invalid_type =
            code(
                self.host
                    .complete(request.mod_scope, v22::SUCCEEDED, b"{}", false),
            );
        let wrong_scope =
            code(
                self.host
                    .set_state(request.handle, request.handle, "calls", b"bad"),
            );
        let oversized = code(self.host.set_state(
            request.handle,
            request.thread_scope,
            "oversized",
            &vec![0; v22::MAX_INPUT + 1],
        ));
        record(
            self.owner,
            "handle-probes",
            &format!(
                ",\"request\":{:?},\"invalid_type\":{invalid_type},\"wrong_scope\":{wrong_scope},\"oversized\":{oversized}",
                handle(request.handle)
            ),
        );
        assert_ne!(invalid_type, 0);
        assert_ne!(wrong_scope, 0);
        assert_ne!(oversized, 0);
        if let Ok(old) = std::env::var("CM_RUNTIME_OLD_HANDLE") {
            let old = parse_handle(&old).expect("previous process handle");
            let old_epoch = code(self.host.complete(old, v22::SUCCEEDED, b"{}", false));
            assert_eq!(old_epoch, v22::STALE);
            record(
                self.owner,
                "old-process-handle",
                &format!(",\"code\":{old_epoch}"),
            );
        }
        if let Ok(path) = std::env::var("CM_RUNTIME_EVENTS")
            && let Ok(events) = std::fs::read_to_string(path)
        {
            for line in events
                .lines()
                .filter(|line| !line.contains(&format!("\"owner\":{:?}", self.owner)))
            {
                if let Some(value) = line.split("\"thread_scope\":\"").nth(1)
                    && let Some(foreign) = value.split('"').next().and_then(parse_handle)
                {
                    let code =
                        code(
                            self.host
                                .set_state(request.handle, foreign, "calls", b"foreign"),
                        );
                    // Shutdown may cancel this request before scope ownership is checked.
                    if code == v22::REQUEST_CANCELLED {
                        return Err("cross-owner probe request cancelled".into());
                    }
                    assert_eq!(code, v22::WRONG_OWNER);
                    record(
                        self.owner,
                        "cross-owner-handle",
                        &format!(",\"code\":{code}"),
                    );
                    break;
                }
            }
        }
        if let Some((old_request, old_thread, old_turn)) = self.previous {
            let stale_request = code(
                self.host
                    .complete(old_request, v22::SUCCEEDED, b"{}", false),
            );
            let old_thread_code = if old_thread == request.thread_scope {
                0
            } else {
                code(
                    self.host
                        .set_state(request.handle, old_thread, "calls", b"wrong-thread"),
                )
            };
            let old_turn_code = if old_turn == request.turn_scope || old_turn == Handle::NONE {
                0
            } else {
                code(
                    self.host
                        .set_state(request.handle, old_turn, "calls", b"wrong-turn"),
                )
            };
            record(
                self.owner,
                "previous-handles",
                &format!(
                    ",\"stale_request\":{stale_request},\"old_thread\":{old_thread_code},\"old_turn\":{old_turn_code}"
                ),
            );
            assert_ne!(stale_request, 0);
            if old_thread != request.thread_scope {
                assert_ne!(old_thread_code, 0);
            }
            if old_turn != request.turn_scope && old_turn != Handle::NONE {
                assert_ne!(old_turn_code, 0);
            }
        }
        self.previous = Some((request.handle, request.thread_scope, request.turn_scope));
        Ok(())
    }

    fn bounds(&self, request: &Request) {
        assert_eq!(
            code(self.host.complete(request.handle, 999, b"{}", false)),
            v22::INVALID
        );
        assert_eq!(
            code(self.host.complete(
                request.handle,
                v22::SUCCEEDED,
                &vec![0; v22::MAX_RESULT + 1],
                false
            )),
            v22::INVALID
        );
        assert_eq!(
            code(
                self.host
                    .set_state(request.handle, request.turn_scope, &"k".repeat(129), b"x")
            ),
            v22::INVALID
        );
        let value = vec![0; v22::MAX_INPUT];
        for index in 0..15 {
            self.host
                .set_state(
                    request.handle,
                    request.turn_scope,
                    &format!("limit{index}"),
                    &value,
                )
                .expect("state below total limit");
        }
        assert_eq!(
            code(
                self.host
                    .set_state(request.handle, request.turn_scope, "limit15", &value)
            ),
            v22::LIMIT
        );
        self.host
            .set_state(request.handle, request.turn_scope, "limit0", b"x")
            .expect("replacement releases quota");
        self.host
            .set_state(request.handle, request.turn_scope, "limit15", &value)
            .expect("quota recovers");
        record(
            self.owner,
            "bounds",
            ",\"invalid_status\":true,\"result_limit\":true,\"key_limit\":true,\"state_total_limit\":true,\"quota_recovered\":true",
        );
    }

    fn dispatch_request(&mut self, request: Request) -> Result<(), String> {
        let _returned = DispatchReturn {
            owner: self.owner,
            request: request.handle,
        };
        let mod_calls = self.count(request.handle, request.mod_scope)?;
        let thread_calls = self.count(request.handle, request.thread_scope)?;
        let turn_calls = self.count(request.handle, request.turn_scope)?;
        record(
            self.owner,
            "dispatch",
            &format!(
                ",\"kind\":{},\"route\":{},\"request\":{:?},\"mod_scope\":{:?},\"thread_scope\":{:?},\"turn_scope\":{:?},\"thread\":{:?},\"turn\":{:?},\"call\":{:?},\"mod_before\":{mod_calls},\"thread_before\":{thread_calls},\"turn_before\":{turn_calls}",
                request.event,
                request.route,
                handle(request.handle),
                handle(request.mod_scope),
                handle(request.thread_scope),
                handle(request.turn_scope),
                request.thread_id,
                request.turn_id,
                request.call_id
            ),
        );
        if self.mode == "handles" {
            self.probes(&request)?;
        }
        if self.mode == "bounds" && request.event == v22::TOOL_CALL {
            self.bounds(&request);
        }
        if self.mode == "lifecycle-error" && request.event == v22::THREAD_START {
            self.host
                .complete(
                    request.handle,
                    v22::FAILED,
                    b"controlled lifecycle failure",
                    true,
                )
                .map_err(|error| format!("{error:?}"))?;
            return Ok(());
        }
        if self.mode == "context-error" && request.event == v22::SECTION {
            self.host
                .complete(
                    request.handle,
                    v22::FAILED,
                    b"controlled context failure",
                    true,
                )
                .map_err(|error| format!("{error:?}"))?;
            return Ok(());
        }
        if self.mode == "tool-error" && request.event == v22::TOOL_CALL {
            self.host
                .complete(
                    request.handle,
                    v22::FAILED,
                    b"controlled tool failure",
                    true,
                )
                .map_err(|error| format!("{error:?}"))?;
            return Ok(());
        }
        if (self.mode == "turn-error" && request.event == v22::TURN_START)
            || (self.mode == "stop-error" && request.event == v22::THREAD_STOP)
        {
            self.host
                .complete(
                    request.handle,
                    v22::FAILED,
                    b"controlled cleanup or turn failure",
                    true,
                )
                .map_err(|error| format!("{error:?}"))?;
            return Ok(());
        }
        if self.mode == "sync-cancel" && request.event == v22::TOOL_CALL {
            record(
                self.owner,
                "worker-entered",
                &format!(",\"request\":{:?}", handle(request.handle)),
            );
            let started = Instant::now();
            while !self
                .host
                .state(request.handle, request.mod_scope, "calls")
                .is_err_and(|error| error.code == v22::REQUEST_CANCELLED)
            {
                assert!(started.elapsed() < Duration::from_secs(45));
                std::thread::sleep(Duration::from_millis(1));
            }
            return self.count(request.handle, request.mod_scope).map(|_| ());
        }
        if ["callback-error", "panic"].contains(&self.mode.as_str())
            && request.event == v22::TOOL_CALL
        {
            self.pending.insert(
                request.handle,
                Arc::new(Pending {
                    cancelled: AtomicBool::new(false),
                    changed: Condvar::new(),
                    lock: Mutex::new(()),
                }),
            );
            let host = self.host;
            std::thread::spawn(move || {
                // Let the ABI callback error win before acknowledging quiescence.
                let started = Instant::now();
                while !host
                    .state(request.handle, request.mod_scope, "calls")
                    .is_err_and(|error| {
                        [v22::ALREADY_COMPLETED, v22::REQUEST_CANCELLED].contains(&error.code)
                    })
                {
                    assert!(
                        started.elapsed() < Duration::from_secs(4),
                        "callback failure did not become terminal"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(
                    [v22::ALREADY_COMPLETED, v22::REQUEST_CANCELLED]
                        .contains(&code(host.complete(request.handle, v22::FAILED, b"", true)))
                );
            });
            if self.mode == "panic" {
                panic!("controlled Mod panic");
            }
            return Err("controlled native callback error".into());
        }
        let file_state = self.file_state(&request)?;
        let output = if request.event == v22::SECTION {
            format!(
                "CM_SECTION_{} thread={} turn={}",
                self.owner, request.thread_id, request.turn_id
            )
            .into_bytes()
        } else if request.event == v22::TOOL_CALL {
            format!("{{\"owner\":{:?},\"arguments\":{},\"mod_before\":{mod_calls},\"thread_before\":{thread_calls},\"turn_before\":{turn_calls},\"file_state\":{}}}",
                self.owner, String::from_utf8_lossy(&request.input),
                file_state.map_or_else(|| "null".into(), |value| format!("{value:?}"))).into_bytes()
        } else {
            b"{}".to_vec()
        };
        if request.event == v22::TOOL_CALL
            && [
                "async",
                "cancel",
                "noncooperative",
                "late",
                "timeout",
                "quiet-barrier",
            ]
            .contains(&self.mode.as_str())
        {
            let pending = Arc::new(Pending {
                cancelled: AtomicBool::new(false),
                changed: Condvar::new(),
                lock: Mutex::new(()),
            });
            self.pending.insert(request.handle, pending.clone());
            let host = self.host;
            let owner = self.owner;
            let mode = self.mode.clone();
            let barrier =
                std::env::var("CM_RUNTIME_BARRIER").map_err(|_| "missing fixture barrier")?;
            if mode == "quiet-barrier" && request.call_id == "native-terminal" {
                host.complete(request.handle, v22::SUCCEEDED, &output, false)
                    .map_err(|error| format!("{error:?}"))?;
            }
            std::thread::spawn(move || {
                record(
                    owner,
                    "worker-entered",
                    &format!(",\"request\":{:?}", handle(request.handle)),
                );
                let started = Instant::now();
                let mut guard = pending.lock.lock().expect("fixture barrier lock");
                while (mode == "quiet-barrier" || !pending.cancelled.load(Ordering::Acquire))
                    && !std::path::Path::new(&barrier).exists()
                {
                    assert!(
                        started.elapsed() < Duration::from_secs(45),
                        "fixture barrier timeout"
                    );
                    guard = pending
                        .changed
                        .wait_timeout(guard, Duration::from_millis(5))
                        .expect("fixture barrier wait")
                        .0;
                }
                drop(guard);
                let cancelled = pending.cancelled.load(Ordering::Acquire);
                if mode == "noncooperative" {
                    record(
                        owner,
                        "noncooperative",
                        &format!(",\"request\":{:?}", handle(request.handle)),
                    );
                    return;
                }
                let status = if cancelled && mode != "late" {
                    v22::CANCELLED
                } else {
                    v22::SUCCEEDED
                };
                let result = code(host.complete(request.handle, status, &output, true));
                record(
                    owner,
                    "worker-complete",
                    &format!(
                        ",\"request\":{:?},\"code\":{result},\"cancelled\":{cancelled}",
                        handle(request.handle)
                    ),
                );
                if cancelled {
                    assert_eq!(result, v22::REQUEST_CANCELLED);
                } else if mode == "quiet-barrier" && request.call_id == "native-terminal" {
                    assert_eq!(result, v22::ALREADY_COMPLETED);
                } else {
                    assert_eq!(result, 0);
                }
            });
        } else {
            self.host
                .complete(request.handle, v22::SUCCEEDED, &output, false)
                .map_err(|error| format!("{error:?}"))?;
            let duplicate = code(
                self.host
                    .complete(request.handle, v22::SUCCEEDED, &output, true),
            );
            assert_eq!(duplicate, v22::ALREADY_COMPLETED);
            record(
                self.owner,
                "duplicate-complete",
                &format!(
                    ",\"request\":{:?},\"code\":{duplicate}",
                    handle(request.handle)
                ),
            );
        }
        Ok(())
    }
}

impl Mod for Fixture {
    fn dispatch(&mut self, request: Request) -> Result<(), String> {
        let handle = request.handle;
        let scope = request.mod_scope;
        let result = self.dispatch_request(request);
        if result.is_err()
            && !self.pending.contains_key(&handle)
            && self
                .host
                .state(handle, scope, "calls")
                .is_err_and(|error| error.code == v22::REQUEST_CANCELLED)
        {
            return Ok(());
        }
        result
    }

    fn cancel(&mut self, request: Handle) -> Result<(), String> {
        record(
            self.owner,
            "cancel",
            &format!(",\"request\":{:?}", handle(request)),
        );
        if let Some(pending) = self.pending.get(&request) {
            pending.cancelled.store(true, Ordering::Release);
            pending.changed.notify_all();
        } else {
            // Ordinary callbacks have returned and no background work owns this request.
            let acknowledged = code(self.host.complete(request, v22::CANCELLED, b"", true));
            assert_eq!(acknowledged, v22::REQUEST_CANCELLED);
            record(
                self.owner,
                "sync-cancel-quiet",
                &format!(",\"request\":{:?},\"code\":{acknowledged}", handle(request)),
            );
        }
        record(
            self.owner,
            "cancel-return",
            &format!(",\"request\":{:?}", handle(request)),
        );
        Ok(())
    }

    fn request_release(&mut self, request: Handle) -> Result<(), String> {
        self.pending.remove(&request);
        record(
            self.owner,
            "request-release",
            &format!(",\"request\":{:?}", handle(request)),
        );
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        assert!(
            self.pending.is_empty(),
            "userdata freed while a native request is still active"
        );
        record(self.owner, "userdata-release", "");
        if self.mode == "release-error" && self.owner == "lifecycle-audit" {
            panic!("controlled userdata release panic");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cm_sdk::abi::{self, Bytes, ErrorBuffer};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::AtomicUsize;

    static CANCELLED: AtomicBool = AtomicBool::new(false);
    static FOREIGN_CALLS: AtomicUsize = AtomicUsize::new(0);
    static COMPLETIONS: AtomicUsize = AtomicUsize::new(0);
    static QUIET: AtomicBool = AtomicBool::new(false);

    fn test_handle(slot: u32) -> Handle {
        Handle {
            epoch: 1,
            slot,
            generation: 1,
        }
    }

    unsafe extern "C" fn complete(
        _: Handle,
        completion: *const v22::Completion,
        _: *mut ErrorBuffer,
    ) -> u32 {
        let completion = unsafe { &*completion };
        if completion.request != test_handle(1) {
            return v22::INVALID;
        }
        if CANCELLED.load(Ordering::Acquire) {
            if completion.status == v22::CANCELLED && completion.flags == v22::QUIESCENT {
                QUIET.store(true, Ordering::Release);
            }
            return v22::REQUEST_CANCELLED;
        }
        if COMPLETIONS.fetch_add(1, Ordering::AcqRel) == 0 {
            abi::OK
        } else {
            v22::ALREADY_COMPLETED
        }
    }

    unsafe extern "C" fn state_get(
        _: Handle,
        _: Handle,
        _: Handle,
        _: Bytes,
        _: *mut v22::Buffer,
        _: *mut ErrorBuffer,
    ) -> u32 {
        if CANCELLED.load(Ordering::Acquire) {
            v22::REQUEST_CANCELLED
        } else {
            v22::NOT_FOUND
        }
    }

    unsafe extern "C" fn state_set(
        instance: Handle,
        _: Handle,
        scope: Handle,
        _: Bytes,
        value: Bytes,
        _: *mut ErrorBuffer,
    ) -> u32 {
        if value.len > v22::MAX_INPUT as u64 || scope == test_handle(1) {
            return v22::INVALID;
        }
        if scope == test_handle(4) {
            FOREIGN_CALLS.fetch_add(1, Ordering::AcqRel);
            CANCELLED.store(instance.generation == 1, Ordering::Release);
            return instance.slot;
        }
        abi::OK
    }

    #[test]
    fn cross_owner_probe_cancellation() {
        let path = std::env::temp_dir().join(format!(
            "cm-shutdown-probe-{}-{}.jsonl",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        writeln!(
            file,
            "{{\"owner\":\"other-fixture\",\"thread_scope\":{:?}}}",
            handle(test_handle(4))
        )
        .unwrap();
        drop(file);
        // A child owns the event-log environment without mutating the test runner's.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "shutdown_probe_cases",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("CM_RUNTIME_EVENTS", &path)
            .env_remove("CM_RUNTIME_OLD_HANDLE")
            .output();
        std::fs::remove_file(&path).unwrap();
        let output = output.unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed;"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "invoked with a private event log by cross_owner_probe_cancellation"]
    fn shutdown_probe_cases() {
        for (probe_code, cancelled, expected) in [
            (v22::WRONG_OWNER, false, Some(true)),
            (v22::REQUEST_CANCELLED, true, Some(true)),
            (v22::REQUEST_CANCELLED, false, Some(false)),
            (abi::OK, false, None),
            (v22::STALE, false, None),
            (v22::INVALID, true, None),
        ] {
            CANCELLED.store(false, Ordering::Release);
            FOREIGN_CALLS.store(0, Ordering::Release);
            COMPLETIONS.store(0, Ordering::Release);
            QUIET.store(false, Ordering::Release);
            let runtime = v22::HostRuntimeApi {
                header: v22::header::<v22::HostRuntimeApi>(),
                instance: Handle {
                    slot: probe_code,
                    generation: u32::from(cancelled),
                    ..test_handle(5)
                },
                complete: Some(complete),
                state_get: Some(state_get),
                state_set: Some(state_set),
                reserved: 0,
            };
            let api = v22::HostApi {
                base: abi::v21::HostApi {
                    base: abi::v2::HostApi {
                        header: v22::header::<v22::HostApi>(),
                        capability: Bytes::from_static(v22::LIFECYCLE),
                        host_build_id: Bytes::from_static("shutdown-probe-test"),
                        next: None,
                        reserved: 0,
                    },
                    capabilities: std::ptr::null(),
                    capability_count: 0,
                    reserved: 0,
                },
                runtime: &runtime,
            };
            let mut fixture = Fixture {
                host: unsafe { Host::negotiate(&api.base.base) }.unwrap(),
                owner: "shutdown-probe",
                mode: "handles".into(),
                pending: BTreeMap::new(),
                previous: None,
            };
            let request = Request {
                handle: test_handle(1),
                mod_scope: test_handle(2),
                thread_scope: test_handle(3),
                turn_scope: Handle::NONE,
                route: 1,
                event: v22::THREAD_START,
                input: b"{}".to_vec(),
                thread_id: "test-thread".into(),
                turn_id: String::new(),
                call_id: String::new(),
            };
            let result = catch_unwind(AssertUnwindSafe(|| fixture.dispatch(request)));
            assert_eq!(FOREIGN_CALLS.load(Ordering::Acquire), 1);
            match expected {
                Some(ok) => assert_eq!(result.unwrap().is_ok(), ok, "code {probe_code}"),
                None => assert!(result.is_err(), "unexpected code {probe_code} was accepted"),
            }
            if probe_code == v22::REQUEST_CANCELLED {
                assert_eq!(COMPLETIONS.load(Ordering::Acquire), 0);
                assert!(fixture.previous.is_none());
                if cancelled {
                    fixture.cancel(test_handle(1)).unwrap();
                    assert!(QUIET.load(Ordering::Acquire));
                    fixture.request_release(test_handle(1)).unwrap();
                }
            } else if probe_code == v22::WRONG_OWNER {
                assert_eq!(COMPLETIONS.load(Ordering::Acquire), 2);
                assert!(fixture.previous.is_some());
            }
        }
    }
}
