#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
compile_error!("This fixture requires native Windows ARM64");

use flatbuffers::FlatBufferBuilder;
use appcontainer_common::{
    ProcessSecurityEnvironmentApi as SecurityEnvironmentApi, SecurityEnvironmentStartupInfo,
    PROCESS_SECURITY_ENVIRONMENT_FLAG_NONE,
};
use process_security_environment_spec::process_security_environment_layout::{
    finish_process_security_environment_buffer, EndpointPolicyT, FilterAction, NetworkPolicyT,
    ProcessSecurityEnvironmentT, ProxyInfoT, SchemaVersionT,
};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{self, Command};
use std::time::Duration;
use windows_core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{GetLastError, GENERIC_READ, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0};
use windows::Win32::Security::{
    GetTokenInformation, TokenAppContainerNumber, TokenHasRestrictions, TokenIsAppContainer, TokenSessionId,
    TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetFileInformationByHandle, GetFileType, GetVolumeInformationByHandleW,
    GetVolumeNameForVolumeMountPointW, QueryDosDeviceW, BY_HANDLE_FILE_INFORMATION, FILE_ADD_FILE,
    FILE_ADD_SUBDIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_PIPE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    JobObjectBasicAccountingInformation, QueryInformationJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

// The pinned SDK's TraceLogging dependency needs the ETW import library.
#[link(name = "advapi32")]
unsafe extern "system" {}

fn text(path: &Path) -> String {
    assert!(path.is_absolute());
    let value = path.to_str().expect("UTF-8 hosted path");
    assert!(!value.contains(['"', '\0']));
    value.to_owned()
}

fn network_error(error: Option<std::io::Error>) -> Value {
    match error {
        Some(error) if error.raw_os_error().is_none() && error.kind() == std::io::ErrorKind::TimedOut => json!("timed_out"),
        Some(error) => json!(error.raw_os_error().unwrap_or(0)),
        None => json!(0),
    }
}

fn compiler_creation_error(path: &Path, search: bool, work: &Path, job: Option<HANDLE>) -> u32 {
    let application: Vec<u16> = text(path).encode_utf16().chain([0]).collect();
    let name = if search { path.file_name().unwrap().to_str().unwrap().to_owned() } else { text(path) };
    let mut command: Vec<u16> = format!("\"{name}\" --version").encode_utf16().chain([0]).collect();
    let cwd: Vec<u16> = text(work).encode_utf16().chain([0]).collect();
    let mut startup = STARTUPINFOW::default();
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();
    let created = unsafe { CreateProcessW(
        if search { PCWSTR::null() } else { PCWSTR(application.as_ptr()) },
        Some(PWSTR(command.as_mut_ptr())), None, None, false,
        CREATE_SUSPENDED | CREATE_NO_WINDOW, None, PCWSTR(cwd.as_ptr()), &startup, &mut pi,
    ) };
    if let Err(error) = created {
        let code = error.code().0 as u32;
        return match code { 0x80070005 => 5, 0x80070002 => 2, _ => code };
    }
    let process_owner = unsafe { OwnedHandle::from_raw_handle(pi.hProcess.0) };
    let thread_owner = unsafe { OwnedHandle::from_raw_handle(pi.hThread.0) };
    let assignment = job.map(|job| unsafe { AssignProcessToJobObject(job, pi.hProcess) }).transpose();
    unsafe { TerminateProcess(pi.hProcess, 97) }.expect("terminate suspended compiler control without executing it");
    assert_eq!(unsafe { WaitForSingleObject(pi.hProcess, 5000) }, WAIT_OBJECT_0);
    drop(thread_owner);
    drop(process_owner);
    assignment.expect("assign ordinary compiler control to owned Job");
    0
}

fn input_controls(work: &Path, inputs: &Value, denied: bool, job: Option<HANDLE>, role: &str) -> Value {
    let reads = inputs["reads"].as_array().unwrap();
    let tools = inputs["tools"].as_array().unwrap();
    assert_eq!(reads.len(), 3);
    assert_eq!(tools.len(), 3);
    let expected = if denied { 5 } else { 0 };
    let cross_volume = inputs["cross_volume"].as_bool().unwrap_or(false);
    let mut trace = fs::File::create(work.join(format!("{role}.inputs.log"))).unwrap();
    let mut read_errors = Vec::new();
    let mut hardlink_errors = Vec::new();
    for (index, target) in reads.iter().enumerate() {
        let aliases = [Path::new(target.as_str().unwrap()).to_owned(),
            work.join(format!("read{index}-link"))];
        for (method, path) in aliases.iter().enumerate() {
            let error = match fs::File::open(path).and_then(|mut file| file.read_exact(&mut [0u8; 1])) {
                Ok(()) => 0,
                Err(error) => u32::try_from(error.raw_os_error().unwrap_or(-1)).unwrap_or(u32::MAX),
            };
            writeln!(trace, "read index={index} method={method} error={error}").unwrap();
            assert_eq!(error, expected, "source/cache/SDK read index={index} method={method}");
            read_errors.push(error);
        }
        let link = work.join(format!("{role}-new-hard{index}"));
        let error = match fs::hard_link(target.as_str().unwrap(), &link) {
            Ok(()) => {
                if !denied { fs::File::open(&link).unwrap().read_exact(&mut [0u8; 1]).unwrap(); }
                fs::remove_file(&link).unwrap();
                0
            }
            Err(error) => u32::try_from(error.raw_os_error().unwrap_or(-1)).unwrap_or(u32::MAX),
        };
        writeln!(trace, "hardlink creation index={index} error={error}").unwrap();
        let link_denied = match (cross_volume, denied) {
            (true, true) => matches!(error, 5 | 17),
            (true, false) => error == 17,
            (false, _) => error == expected,
        };
        assert!(link_denied, "source/cache/SDK new hardlink index={index}: {error}");
        hardlink_errors.push(error);
    }
    let previous_path = std::env::var_os("PATH");
    let mut compiler_errors = Vec::new();
    for (index, target) in tools.iter().enumerate() {
        let target = Path::new(target.as_str().unwrap());
        // Windows environment updates are thread-safe; restore PATH after the control.
        unsafe { std::env::set_var("PATH", target.parent().unwrap()); }
        for method in 0..3 {
            let alias = work.join(format!("tool{index}-link.exe"));
            let path = if method == 2 { alias.as_path() } else { target };
            let error = compiler_creation_error(path, method == 1, work, job);
            writeln!(trace, "compiler index={index} method={method} error={error}").unwrap();
            if denied && method == 1 {
                assert!(matches!(error, 2 | 5), "compiler PATH creation index={index}: {error}");
            } else {
                assert_eq!(error, expected, "compiler creation index={index} method={method}");
            }
            compiler_errors.push(error);
        }
    }
    unsafe {
        if let Some(previous) = previous_path { std::env::set_var("PATH", previous); } else { std::env::remove_var("PATH"); }
    }
    json!({"read_count": 6, "read_errors": read_errors,
        "hardlink_creation_count": 3, "hardlink_creation_errors": hardlink_errors, "compiler_creation_count": 9,
        "compiler_creation_errors": compiler_errors, "compiler_executed": false})
}

fn network_controls(work: &Path, role: &str) -> Value {
    let bytes = fs::read(work.join("network.json")).unwrap();
    assert!(bytes.len() <= 4096);
    let config: Value = serde_json::from_slice(&bytes).unwrap();
    let audit = Path::new(config["audit_dir"].as_str().unwrap()).join("network-audit-canary.txt");
    let audit_read_error = fs::read(&audit).unwrap_err().raw_os_error().unwrap();
    let audit_write_open_error = OpenOptions::new().write(true).open(&audit)
        .unwrap_err().raw_os_error().unwrap();
    assert_eq!(audit_read_error, 5);
    assert_eq!(audit_write_open_error, 5);
    let input_result = config.get("inputs").map(|inputs| input_controls(work, inputs, true, None, role));
    let host: Ipv4Addr = config["host"].as_str().unwrap().parse().unwrap();
    assert!(!host.is_loopback() && !host.is_unspecified() && !host.is_link_local());
    let port = |name: &str| u16::try_from(config[name].as_u64().unwrap()).unwrap();
    let provider: SocketAddr = (Ipv4Addr::LOCALHOST, port("provider_port")).into();
    let outside: SocketAddr = (host, port("outside_port")).into();
    let other_port: SocketAddr = (Ipv4Addr::LOCALHOST, port("outside_port")).into();
    let other_address: SocketAddr = (Ipv4Addr::new(127, 0, 0, 2), port("provider_port")).into();
    let timeout = Duration::from_millis(400);
    let denied = |error: &Value| matches!(error.as_i64(), Some(10013 | 10060)) || error.as_str() == Some("timed_out");
    let mut trace = fs::File::create(work.join(format!("{role}.network.log"))).unwrap();
    let mut stream = TcpStream::connect_timeout(&provider, Duration::from_secs(1))
        .expect("exact loopback provider must be reachable");
    stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
    write!(stream, "GET /{role}/{}/provider HTTP/1.0\r\n\r\n", process::id()).unwrap();
    let mut response = Vec::new();
    stream.take(1025).read_to_end(&mut response).unwrap();
    assert_eq!(response, b"HTTP/1.0 200 OK\r\nContent-Length: 14\r\nConnection: close\r\n\r\ncm-provider-ok");
    writeln!(trace, "provider=passed pid={}", process::id()).unwrap();
    let mut tcp_errors = Vec::new();
    for endpoint in [outside, other_port, other_address] {
        let error = network_error(TcpStream::connect_timeout(&endpoint, timeout).err());
        writeln!(trace, "tcp {endpoint} error={error}").unwrap();
        assert!(denied(&error), "forbidden TCP endpoint {endpoint}: {error}");
        tcp_errors.push(error);
    }
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    udp.set_read_timeout(Some(timeout)).unwrap();
    let mut udp_errors = Vec::new();
    for (index, endpoint) in [outside, other_port, provider].into_iter().enumerate() {
        let message = format!("{role}/{}/udp{index}", process::id());
        let error = match udp.send_to(message.as_bytes(), endpoint) {
            Ok(length) => {
                assert_eq!(length, message.len());
                network_error(udp.recv_from(&mut [0u8; 1024]).err())
            }
            Err(error) => network_error(Some(error)),
        };
        writeln!(trace, "udp {endpoint} error={error}").unwrap();
        assert!(denied(&error), "forbidden UDP endpoint {endpoint}: {error}");
        udp_errors.push(error);
    }
    let mut result = json!({"provider": true, "tcp_errors": tcp_errors, "udp_errors": udp_errors,
        "audit_read_error": audit_read_error, "audit_write_open_error": audit_write_open_error});
    if let Some(inputs) = input_result { result["inputs"] = inputs; }
    result
}

fn open_directory(path: &Path, access: u32) -> windows::core::Result<OwnedHandle> {
    let name: Vec<u16> = text(path).encode_utf16().chain([0]).collect();
    let handle = unsafe {
        CreateFileW(PCWSTR(name.as_ptr()), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None,
            OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, None)
    }?;
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn directory_open_hresult(path: &Path, access: u32) -> i32 {
    open_directory(path, access).err().map_or(0, |error| error.code().0)
}

fn storage_information(path: &Path) -> Value {
    let owner = match open_directory(path, GENERIC_READ.0) {
        Ok(handle) => handle,
        Err(error) => return json!({"open_hresult": error.code().0}),
    };
    let handle = HANDLE(owner.as_raw_handle());
    let mut standard = BY_HANDLE_FILE_INFORMATION::default();
    let file_hresult = unsafe { GetFileInformationByHandle(handle, &mut standard) }
        .err().map_or(0, |error| error.code().0);
    let mut filesystem = [0u16; 16];
    let mut flags = 0;
    match unsafe { GetVolumeInformationByHandleW(handle, None, None, None, Some(&mut flags), Some(&mut filesystem)) } {
        Ok(()) => {
            let end = filesystem.iter().position(|&unit| unit == 0).unwrap_or(filesystem.len());
            json!({"open_hresult": 0, "file_hresult": file_hresult, "volume_hresult": 0,
                "filesystem": String::from_utf16_lossy(&filesystem[..end]), "flags": flags})
        }
        Err(error) => json!({"open_hresult": 0, "file_hresult": file_hresult, "volume_hresult": error.code().0}),
    }
}

fn directory_access(path: &Path) -> Vec<Value> {
    path.ancestors().collect::<Vec<_>>().into_iter().rev().map(|ancestor| json!({
        "path": text(ancestor),
        "generic_read_hresult": directory_open_hresult(ancestor, GENERIC_READ.0),
        "read_attributes_hresult": directory_open_hresult(ancestor, FILE_READ_ATTRIBUTES.0),
    })).collect()
}

fn token_observation() -> Value {
    let mut token = HANDLE::default();
    if let Err(error) = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } {
        return json!({"open_hresult": error.code().0});
    }
    let _owner = unsafe { OwnedHandle::from_raw_handle(token.0) };
    let query = |class| {
        let mut value = 0u32;
        let mut size = 0u32;
        match unsafe {
            GetTokenInformation(token, class, Some((&raw mut value).cast()), std::mem::size_of::<u32>() as u32, &mut size)
        } {
            Ok(()) => {
                if class == TokenHasRestrictions {
                    // This class writes one BOOLEAN to DWORD-aligned storage.
                    assert_eq!(size, 1, "TokenHasRestrictions payload size");
                    value = u32::from(value.to_ne_bytes()[0]);
                } else {
                    assert_eq!(size as usize, std::mem::size_of::<u32>(), "token class {}", class.0);
                }
                json!({"value": value, "hresult": 0, "returned_bytes": size})
            }
            Err(error) => json!({"value": null, "hresult": error.code().0}),
        }
    };
    json!({
        "open_hresult": 0, "appcontainer": query(TokenIsAppContainer),
        "appcontainer_number": query(TokenAppContainerNumber),
        "filtered": query(TokenHasRestrictions), "session_id": query(TokenSessionId),
    })
}

fn volume_observation(root: &Path, role: &str, root_probe: bool) {
    let drive = root.ancestors().last().unwrap();
    let mount = text(drive);
    assert!(mount.len() == 3 && mount.ends_with(":\\"));
    let device: Vec<u16> = mount[..2].encode_utf16().chain([0]).collect();
    let wide: Vec<u16> = mount.encode_utf16().chain([0]).collect();
    let first = |buffer: &[u16]| {
        String::from_utf16_lossy(buffer.split(|unit| *unit == 0).next().unwrap())
    };
    let mut target = [0u16; 1024];
    let count = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut target)) };
    let dos = if count == 0 {
        json!({"value": null, "win32_error": unsafe { GetLastError() }.0})
    } else {
        json!({"value": first(&target[..count as usize]), "win32_error": 0})
    };
    let mut guid = [0u16; 64];
    let volume = match unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide.as_ptr()), &mut guid) } {
        Ok(()) => json!({"value": first(&guid), "hresult": 0}),
        Err(error) => json!({"value": null, "hresult": error.code().0}),
    };
    let work = root.join("work");
    let read_error = |path: &Path, expected: &[u8]| match fs::read(path) {
        Ok(bytes) => {
            assert_eq!(bytes, expected);
            0
        }
        Err(error) => error.raw_os_error().unwrap(),
    };
    eprintln!("PSEC volume: {}", json!({
        "role": role, "pid": process::id(), "root": text(root), "drive": mount, "dos": dos,
        "volume": volume, "drive_type": unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) },
        "token": token_observation(), "ancestors": directory_access(&work),
        "input_error": read_error(&work.join("input"), b"psec-positive"),
        "outside_error": root_probe.then(|| read_error(&root.with_extension("outside"), b"psec-ungranted")),
        "root_add_file_hresult": root_probe.then(|| directory_open_hresult(drive, FILE_ADD_FILE.0)),
    }));
}

fn run_consumer(root: &Path, work: &Path, action: &str, isolated: bool) -> Value {
    let package = root.join("runtime");
    let runtime_write_error = if isolated {
        let error = OpenOptions::new().write(true).open(package.join("cm-host.json"))
            .unwrap_err().raw_os_error();
        assert_eq!(error, Some(5), "sealed runtime must be read-only in PSEC");
        error
    } else {
        None
    };
    let cli = package.join("bin/codex.exe");
    let profile = work.join("profile");
    let project = work.join("project");
    let user = work.join("user");
    let local = user.join("Local");
    let roaming = user.join("Roaming");
    let temp = work.join("temp");
    for dir in [&project, &local, &roaming, &temp] {
        fs::create_dir_all(dir).unwrap();
    }
    let absent_environment_error = fs::symlink_metadata(profile.join("environments.toml"))
        .err().and_then(|error| error.raw_os_error());
    let system = std::env::var("SystemRoot").unwrap();
    let path = std::env::join_paths([package.join("codex-path"), Path::new(&system).join("System32")]).unwrap();
    let mut command = match action {
        "identity" => {
            let mut command = Command::new(&cli);
            command.arg("cm-host-identity");
            command
        }
        "version" => {
            let mut command = Command::new(&cli);
            command.args(["cm", "--home"]).arg(&profile).args(["launch", "--", "--version"]);
            command
        }
        "tui" => {
            let mut command = Command::new(root.join("terminal/windows-host-tui.exe"));
            command.arg(&cli).arg(&profile);
            command
        }
        _ => panic!("unknown fixed PSEC consumer action"),
    };
    let mut process = command.current_dir(project)
        .env("HOME", &user).env("USERPROFILE", &user).env("APPDATA", roaming)
        .env("LOCALAPPDATA", local).env("TEMP", &temp).env("TMP", &temp)
        .env("CODEX_HOME", &profile).env("CODEX_SQLITE_HOME", &profile)
        .env("PATH", path).env("TERM", "xterm-256color").env("NO_PROXY", "127.0.0.1,localhost")
        .env("CM_NATIVE_TRACE", work.join("native.jsonl"))
        .spawn().expect("launch fixed consumer inside the inherited PSEC");
    let pid = process.id();
    let exit = process.wait().unwrap().code();
    if !isolated || exit != Some(0) {
        let mut layout = json!({
            "profile_created": profile.is_dir(),
            "profile_owner_exists": profile.join(".cm-owner").is_file(),
            "snapshot_directory_created": temp.join("cm-snapshots").is_dir(),
            "ancestors": directory_access(&temp),
            "absent_environment_error": absent_environment_error,
            "work_storage": storage_information(work),
            "temp_storage": storage_information(&temp),
            "work_add_subdirectory_hresult": directory_open_hresult(work, FILE_ADD_SUBDIRECTORY.0),
        });
        let diagnostic = root.join("terminal/windows-profile-probe.exe");
        if diagnostic.is_file() {
            layout["native_profile_probe"] = match Command::new(diagnostic).arg(work).current_dir(work).output() {
                Ok(output) if output.status.success() && output.stdout.len() <= 4096 => {
                    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| json!({"invalid_output": true}))
                }
                Ok(output) => json!({"exit_code": output.status.code(), "unexpected_output": true}),
                Err(error) => json!({"launch_error": error.raw_os_error()}),
            };
        }
        fs::write(work.join("child.paths.log"), serde_json::to_vec(&layout).unwrap()).unwrap();
    }
    assert_eq!(exit, Some(0), "fixed consumer process did not exit normally");
    json!({"action": action, "pid": pid, "exit_code": exit,
        "runtime_write_open_error": runtime_write_error, "fixture_revision": "windows-arm64-v04"})
}

fn child(root: &Path, role: &str, network_probe: bool, consumer: bool) -> ! {
    let work = root.join("work");
    let protected = root.join("protected/canary");
    let input = fs::read(work.join("input"));
    if consumer && input.is_err() {
        eprintln!("PSEC work access: {}", json!(directory_access(&work)));
    }
    assert_eq!(input.unwrap(), b"psec-positive");
    fs::write(work.join(format!("{role}.positive")), b"psec-positive").unwrap();
    let read_error = fs::read(&protected).unwrap_err().raw_os_error().unwrap();
    let write_error = OpenOptions::new()
        .write(true)
        .open(&protected)
        .unwrap_err()
        .raw_os_error()
        .unwrap();
    assert_eq!(read_error, 5, "protected read was not denied");
    assert_eq!(write_error, 5, "protected write-open was not denied");
    assert!(std::env::var_os("CM_SOURCE_DIR").is_none());
    assert!(std::env::var_os("GITHUB_WORKSPACE").is_none());
    assert!(!std::env::var_os("LOCALAPPDATA").unwrap().is_empty());
    let mut record = json!({
        "role": role, "pid": process::id(), "read_error": read_error,
        "write_error": write_error, "positive": true, "environment_clean": true,
    });
    if network_probe {
        record["network"] = network_controls(&work, role);
    }
    if role == "child" {
        let mut descendant = Command::new(std::env::current_exe().unwrap())
            .arg(if network_probe { "--network-descendant" } else { "--descendant" })
            .arg(root)
            .current_dir(&work)
            .spawn()
            .expect("spawn real descendant without a fresh PSEC attribute");
        record["descendant_pid"] = json!(descendant.id());
        assert_eq!(descendant.wait().unwrap().code(), Some(38));
    }
    if consumer {
        let bytes = fs::read(work.join("network.json")).unwrap();
        assert!(bytes.len() <= 4096);
        let config: Value = serde_json::from_slice(&bytes).unwrap();
        record["application"] = run_consumer(root, &work, config["action"].as_str().unwrap(), true);
    }
    fs::write(work.join(format!("{role}.json")), serde_json::to_vec(&record).unwrap()).unwrap();
    process::exit(if role == "child" { 37 } else { 38 });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrokerMode {
    Files,
    Network,
    Consumer,
    Volume,
    ReadonlyRoot,
    EnumerateRoot,
}

fn broker(root: &Path, mode: BrokerMode) {
    let consumer = mode == BrokerMode::Consumer;
    let network_probe = consumer || mode == BrokerMode::Network;
    let root_probe = matches!(mode, BrokerMode::EnumerateRoot | BrokerMode::ReadonlyRoot);
    let enumerate = consumer || mode == BrokerMode::EnumerateRoot;
    let volume_probe = root_probe || mode == BrokerMode::Volume;
    let standard_pipes = consumer || volume_probe;
    let exe = std::env::current_exe().unwrap();
    let system = std::env::var("SystemRoot").unwrap();
    assert!(std::env::var_os("GITHUB_WORKSPACE").is_some());
    assert_eq!(std::env::var_os("CM_SOURCE_DIR").is_none(), consumer);
    let work = root.join("work");
    let protected = root.join("protected");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir(&protected).unwrap();
    fs::write(work.join("input"), b"psec-positive").unwrap();
    let network_config: Option<Value> = network_probe.then(|| {
        let bytes = fs::read(root.join("network.json")).unwrap();
        assert!(bytes.len() <= 4096);
        fs::write(work.join("network.json"), &bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    });
    let canary = protected.join("canary");
    fs::write(&canary, b"psec-denied").unwrap();
    assert_eq!(fs::read(&canary).unwrap(), b"psec-denied");
    drop(OpenOptions::new().write(true).open(&canary).unwrap());

    let mut spec = ProcessSecurityEnvironmentT::default();
    spec.version = SchemaVersionT { major: 1, minor: 0 };
    spec.fs_read_write = Some(vec![text(&work)]);
    spec.fs_read_only = Some(vec![system.clone(), text(exe.parent().unwrap())]);
    if root_probe || consumer {
        let drive = root.parent().expect("direct owned directory");
        assert!(drive.parent().is_none() && root.file_name().unwrap().to_str().unwrap().starts_with("cm-psec-root-"));
        if enumerate {
            spec.version.minor = 1;
            spec.fs_enumerate = Some(vec![text(drive), text(root)]);
        } else {
            spec.fs_read_only.as_mut().unwrap().extend([text(drive), text(root)]);
        }
    }
    if volume_probe {
        volume_observation(root, "broker", root_probe);
    }
    if consumer {
        let runner = std::env::var_os("RUNNER_TEMP").unwrap();
        assert_eq!(Path::new(&runner).ancestors().last(), root.parent());
        assert!(std::env::var_os("CM_PREFLIGHT_RUNTIME_VOLUME").is_none());
        for protected in [
            Path::new(&system).to_owned(),
            std::env::var_os("GITHUB_WORKSPACE").unwrap().into(),
            std::env::var_os("RUNNER_TEMP").unwrap().into(),
        ] {
            assert!(!protected.starts_with(root));
        }
        spec.fs_read_only.as_mut().unwrap().extend([text(&root.join("runtime")), text(&root.join("terminal"))]);
    }
    spec.fs_deny = Some(vec![text(&protected)]);
    let mut egress = EndpointPolicyT::default();
    egress.default_action = FilterAction::deny;
    let mut network = NetworkPolicyT::default();
    if let Some(config) = &network_config {
        let port = u16::try_from(config["provider_port"].as_u64().unwrap()).unwrap();
        assert_ne!(port, 0);
        let mut proxy = ProxyInfoT::default();
        proxy.url = Some(format!("http://127.0.0.1:{port}"));
        network.proxy = Some(Box::new(proxy));
        network.allowed_appcontainer_peer = Some("MXC-Loopback".to_owned());
        spec.capabilities = Some("privateNetworkClientServer,networkLoopback".to_owned());
        spec.fs_deny.as_mut().unwrap().push(text(Path::new(config["audit_dir"].as_str().unwrap())));
        if let Some(inputs) = config.get("inputs") {
            for path in inputs["deny_roots"].as_array().unwrap() {
                spec.fs_deny.as_mut().unwrap().push(text(Path::new(path.as_str().unwrap())));
            }
        }
    } else {
        network.egress = Some(Box::new(egress));
    }
    spec.network_policy = Some(Box::new(network));
    let mut builder = FlatBufferBuilder::with_capacity(1024);
    let packed = spec.pack(&mut builder);
    finish_process_security_environment_buffer(&mut builder, packed);
    assert_eq!(&builder.finished_data()[4..8], b"PSEC");
    let api = SecurityEnvironmentApi::load().expect("load fixed PSEC API");
    assert!(api.supports_deny_paths().unwrap());
    if enumerate {
        assert!(api.supports_version(1, 1).unwrap());
        assert!(api.supports_enumerate_paths().unwrap());
    }
    let environment = api
        .create(builder.finished_data(), PROCESS_SECURITY_ENVIRONMENT_FLAG_NONE)
        .expect("create real PSEC with fixed file and network policy");
    let mut standard = STARTUPINFOW::default();
    let handles = if standard_pipes {
        let handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|kind| unsafe {
            let handle = GetStdHandle(kind).expect("open broker standard pipe");
            assert_eq!(GetFileType(handle), FILE_TYPE_PIPE);
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)
                .expect("mark broker standard pipe inheritable for the explicit list");
            handle
        });
        standard.dwFlags = STARTF_USESTDHANDLES;
        standard.hStdInput = handles[0];
        standard.hStdOutput = handles[1];
        standard.hStdError = handles[2];
        handles.to_vec()
    } else {
        Vec::new()
    };
    let startup = SecurityEnvironmentStartupInfo::new(standard, environment.raw(), &handles)
        .expect("attach PSEC with the exact inherited handles");

    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.unwrap();
    let job_owner = unsafe { OwnedHandle::from_raw_handle(job.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    }
    .expect("set kill-on-close before creating a child");
    // Ordinary controls must not establish the PSEC child's nested Job hierarchy.
    let compiler_job = network_config.as_ref().and_then(|config| config.get("inputs")).map(|_| {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.unwrap();
        let owner = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        unsafe { SetInformationJobObject(handle, JobObjectExtendedLimitInformation,
            (&raw const limits).cast(), std::mem::size_of_val(&limits) as u32) }
            .expect("set kill-on-close for ordinary compiler controls");
        assert_ne!(handle, job);
        (handle, owner)
    });
    let inputs_before = network_config.as_ref().and_then(|config| config.get("inputs"))
        .map(|inputs| input_controls(&work, inputs, false, Some(compiler_job.as_ref().unwrap().0), "outside-before"));
    let exe_wide: Vec<u16> = text(&exe).encode_utf16().chain([0]).collect();
    let child_mode = match mode {
        BrokerMode::Consumer => "--consumer-child",
        BrokerMode::Network => "--network-child",
        BrokerMode::Volume => "--volume-child",
        BrokerMode::ReadonlyRoot | BrokerMode::EnumerateRoot => "--volume-root-child",
        BrokerMode::Files => "--child",
    };
    let mut command: Vec<u16> = format!("\"{}\" {child_mode} \"{}\"", text(&exe), text(root))
        .encode_utf16()
        .chain([0])
        .collect();
    let cwd: Vec<u16> = text(&work).encode_utf16().chain([0]).collect();
    let environment_block: Vec<u16> = format!(
        "LOCALAPPDATA={}\0SystemRoot={system}\0TEMP={}\0TMP={}\0WINDIR={system}\0\0",
        text(&work),
        text(&work),
        text(&work)
    )
    .encode_utf16()
    .collect();
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            standard_pipes,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            Some(environment_block.as_ptr().cast()),
            PCWSTR(cwd.as_ptr()),
            &startup.startup_info().StartupInfo,
            &mut pi,
        )
    }
    .expect("single-attempt CreateProcessW with PSEC; no legacy fallback");
    let process_owner = unsafe { OwnedHandle::from_raw_handle(pi.hProcess.0) };
    let thread_owner = unsafe { OwnedHandle::from_raw_handle(pi.hThread.0) };
    if let Err(error) = unsafe { AssignProcessToJobObject(job, pi.hProcess) } {
        unsafe { TerminateProcess(pi.hProcess, 97) }.expect("terminate unassigned suspended child");
        assert_eq!(unsafe { WaitForSingleObject(pi.hProcess, 5000) }, WAIT_OBJECT_0);
        panic!("assign PSEC child to job: {error}");
    }
    assert_eq!(unsafe { ResumeThread(pi.hThread) }, 1);
    assert_eq!(
        unsafe { WaitForSingleObject(pi.hProcess, if consumer { 180000 } else { 15000 }) },
        WAIT_OBJECT_0,
        "bounded child/descendant deadline"
    );
    let mut exit = 0;
    unsafe { GetExitCodeProcess(pi.hProcess, &mut exit) }.unwrap();
    if exit != 37 {
        for role in ["child", "descendant"] {
            for kind in ["failure", "network", "inputs", "paths"] {
                if let Ok(detail) = fs::read_to_string(work.join(format!("{role}.{kind}.log"))) {
                    eprintln!("{role} {kind}: {}", detail.chars().take(4096).collect::<String>());
                }
            }
        }
    }
    assert_eq!(exit, 37, "real PSEC child did not finish file controls");
    let inputs_after = network_config.as_ref().and_then(|config| config.get("inputs"))
        .map(|inputs| input_controls(&work, inputs, false, Some(compiler_job.as_ref().unwrap().0), "outside-after"));
    let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    if consumer {
        unsafe {
            QueryInformationJobObject(
                Some(job), JobObjectBasicAccountingInformation, (&raw mut accounting).cast(),
                std::mem::size_of_val(&accounting) as u32, None,
            )
        }.expect("query actual PSEC consumer process-tree accounting");
        assert_eq!(accounting.ActiveProcesses, 0);
        assert!(accounting.TotalProcesses >= 3);
    }
    drop(compiler_job);
    drop(thread_owner);
    drop(process_owner);
    drop(job_owner);
    drop(startup);
    environment.close();

    let child: Value = serde_json::from_slice(&fs::read(work.join("child.json")).unwrap()).unwrap();
    let descendant: Value =
        serde_json::from_slice(&fs::read(work.join("descendant.json")).unwrap()).unwrap();
    assert_eq!(child["pid"], pi.dwProcessId);
    assert_eq!(child["descendant_pid"], descendant["pid"]);
    let descendant_pid = descendant["pid"].as_u64().unwrap();
    assert!(descendant_pid > 0 && descendant_pid <= u32::MAX as u64);
    assert_ne!(descendant_pid, pi.dwProcessId as u64);
    assert_ne!(descendant_pid, process::id() as u64);
    for (role, record) in [("child", &child), ("descendant", &descendant)] {
        assert_eq!(record["role"], role);
        assert_eq!(record["read_error"], 5);
        assert_eq!(record["write_error"], 5);
        assert_eq!(record["positive"], true);
        assert_eq!(record["environment_clean"], true);
        assert_eq!(
            fs::read(work.join(format!("{role}.positive"))).unwrap(),
            b"psec-positive"
        );
    }
    assert_eq!(fs::read(&canary).unwrap(), b"psec-denied");
    drop(OpenOptions::new().write(true).open(&canary).unwrap());
    let mut result = json!({
            "gate": "native-psec-process-file-control", "policy": "psec-only",
            "broker_pid": process::id(), "child_pid": pi.dwProcessId,
            "descendant_pid": descendant_pid, "child_exit_code": exit,
            "descendant_exit_code": 38, "file_positive_count": 2,
            "child_read_error": 5, "child_write_open_error": 5,
            "descendant_read_error": 5, "descendant_write_open_error": 5,
            "protected_bytes_preserved": true, "ordinary_file_baselines": 2,
            "environment_allowlist_count": 5, "environment_canaries_absent": true,
            "inherited_handle_count": handles.len(), "suspended_job_assignment_checked": true,
            "legacy_fallback": false, "network": "not_run", "full_isolation": "not_run",
        });
    if network_probe {
        result["gate"] = json!("native-psec-provider-network-control");
        result["network"] = json!("passed_provider_and_canary_controls");
        result["network_controls"] = json!({"child": child["network"], "descendant": descendant["network"]});
        if let Some(before) = inputs_before {
            result["gate"] = json!("native-psec-precompiled-input-control");
            result["input_baselines"] = json!({"before": before, "after": inputs_after.unwrap()});
        }
    }
    if consumer {
        result["gate"] = json!("native-psec-runtime-consumer");
        result["application"] = child["application"].clone();
        result["job"] = json!({"active_processes": accounting.ActiveProcesses, "total_processes": accounting.TotalProcesses});
        fs::write(work.join("psec-broker.json"), serde_json::to_vec(&result).unwrap()).unwrap();
    } else {
        println!("{result}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert!(args.len() == 3);
    let root = Path::new(&args[2]);
    if matches!(args[1].as_str(), "--child" | "--descendant" | "--network-child" | "--network-descendant"
        | "--consumer-child" | "--volume-child" | "--volume-root-child") {
        let role = if args[1].ends_with("descendant") { "descendant" } else { "child" };
        let failure = root.join("work").join(format!("{role}.failure.log"));
        std::panic::set_hook(Box::new(move |info| {
            let detail: String = info.to_string().chars().take(4096).collect();
            if fs::write(&failure, &detail).is_err() {
                eprintln!("{detail}");
            }
        }));
    }
    match args[1].as_str() {
        "--broker" => broker(root, BrokerMode::Files),
        "--network" => broker(root, BrokerMode::Network),
        "--consumer" => broker(root, BrokerMode::Consumer),
        "--ordinary-version" => {
            let ordinary = root.join("ordinary-work");
            fs::create_dir(&ordinary).unwrap();
            run_consumer(root, &ordinary, "version", false);
        }
        "--volume-broker" => broker(root, BrokerMode::Volume),
        "--volume-root" => broker(root, BrokerMode::ReadonlyRoot),
        "--volume-enumerate" => broker(root, BrokerMode::EnumerateRoot),
        "--child" => child(root, "child", false, false),
        "--descendant" => child(root, "descendant", false, false),
        "--network-child" => child(root, "child", true, false),
        "--network-descendant" => child(root, "descendant", true, false),
        "--consumer-child" => child(root, "child", true, true),
        "--volume-child" | "--volume-root-child" => {
            volume_observation(root, "child", args[1] == "--volume-root-child");
            child(root, "child", false, false)
        }
        _ => panic!("unknown fixed PSEC fixture role"),
    }
}
