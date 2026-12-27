// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! Offline provenance is independent of package integrity, ABI and state compatibility.
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs::File;
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::unix::fs::{DirBuilderExt, symlink};
#[cfg(not(windows))]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Child;
use std::process::{Command, Stdio};
#[cfg(windows)]
mod windows;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows::Child;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::LoadError;
use crate::loader::{self, InputPin, InstallationSnapshot};

const LIMIT: u64 = 2 * 1024 * 1024;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const POLICY: &str = include_str!("distribution-policy.json");
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const POLICY: &str = include_str!("distribution-policy-arm64.json");
#[cfg(all(windows, target_arch = "x86_64"))]
const POLICY: &str = include_str!("distribution-policy-windows-x64.json");
#[cfg(all(windows, target_arch = "aarch64"))]
const POLICY: &str = include_str!("distribution-policy-windows-arm64.json");
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const POLICY: &str = include_str!("distribution-policy-macos-x64.json");
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const POLICY: &str = include_str!("distribution-policy-macos-arm64.json");
const ROOT: &[u8] = include_bytes!("distribution-root.jsonl");

fn failure(message: &str) -> LoadError {
    LoadError::input("distribution_provenance", "", message)
}

fn sha(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub repository: String,
    pub repository_id: u64,
    pub sha: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signer {
    pub repository: String,
    pub repository_id: u64,
    pub workflow: String,
    pub workflow_sha: String,
    pub run_id: u64,
    pub attempt: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    archive_sha256: String,
    archive_size: u64,
    object_sha256: String,
    manifest_sha256: String,
    payload_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema_version: u32,
    domain: String,
    role: String,
    name: String,
    version: String,
    target: String,
    source: Source,
    signer: Signer,
    production_origin: Value,
    artifact: Artifact,
    contracts: Value,
    materials: BTreeMap<String, String>,
    policy_sha256: String,
}

/// The evidence bytes are stored in the immutable generation, never a trusted boolean.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    pub object_sha256: String,
    receipt: String,
    bundle: String,
}

fn receipt(bytes: &[u8]) -> Result<Receipt, LoadError> {
    if bytes.len() > 256 * 1024 {
        return Err(failure("receipt exceeds bound"));
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| failure("invalid receipt JSON"))?;
    if crate::config::json_bytes(&value) != bytes {
        return Err(failure(
            "receipt is not canonical JSON or has duplicate keys",
        ));
    }
    let parsed: Receipt = serde_json::from_value(value)
        .map_err(|_| failure("unknown receipt fields or invalid types"))?;
    let policy: Value = serde_json::from_str(POLICY).expect("embedded distribution policy");
    if parsed.schema_version != 1
        || parsed.domain != "cm.release-receipt.v1"
        || !["host", "mod"].contains(&parsed.role.as_str())
        || parsed.name.is_empty()
        || parsed.name.len() > 128
        || parsed.version.is_empty()
        || parsed.version.len() > 128
        || parsed.target != loader::TARGET
        || Some(parsed.source.repository.as_str()) != policy["source_repository"].as_str()
        || Some(parsed.source.repository_id) != policy["source_repository_id"].as_u64()
        || !sha(&parsed.source.sha, 40)
        || Some(parsed.signer.repository.as_str()) != policy["builder_repository"].as_str()
        || Some(parsed.signer.repository_id) != policy["builder_repository_id"].as_u64()
        || Some(parsed.signer.workflow.as_str()) != policy["workflow"].as_str()
        || !sha(&parsed.signer.workflow_sha, 40)
        || parsed.signer.run_id == 0
        || parsed.signer.attempt == 0
        || parsed.policy_sha256 != loader::hash(POLICY.as_bytes())
        || parsed.artifact.archive_size == 0
        || !loader::digest(&parsed.artifact.archive_sha256)
        || !loader::digest(&parsed.artifact.object_sha256)
        || !loader::digest(&parsed.artifact.manifest_sha256)
        || !loader::digest(&parsed.artifact.payload_sha256)
        || parsed
            .production_origin
            .as_object()
            .is_none_or(|v| v.is_empty())
        || !parsed.contracts.is_object()
        || parsed.materials.len() != 3
        || ["sbom", "notice", "source"].iter().any(|name| {
            parsed
                .materials
                .get(*name)
                .is_none_or(|v| !loader::digest(v))
        })
    {
        return Err(failure("receipt violates the fixed distribution policy"));
    }
    Ok(parsed)
}

#[cfg(target_os = "linux")]
fn parent_path(file: &File) -> PathBuf {
    format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd()).into()
}

fn proof_path(snapshot: &loader::Snapshot) -> PathBuf {
    #[cfg(target_os = "linux")]
    return parent_path(snapshot);
    #[cfg(any(windows, target_os = "macos"))]
    loader::snapshot_path(snapshot)
}

#[cfg(target_os = "linux")]
struct BundleAlias(crate::profile::Directory);

#[cfg(target_os = "linux")]
impl BundleAlias {
    fn new(bundle: &File) -> Result<Self, LoadError> {
        let path = std::env::temp_dir().join(crate::profile::temporary("distribution"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| failure("cannot create private proof directory"))?;
        let directory = match crate::profile::Directory::open(&path) {
            Ok(directory) => directory,
            Err(_) => {
                let _ = std::fs::remove_dir(&path);
                return Err(failure("cannot pin private proof directory"));
            }
        };
        let alias = Self(directory);
        // gh selects its bundle parser by extension; keep the bytes in the sealed snapshot.
        symlink(parent_path(bundle), alias.path())
            .map_err(|_| failure("cannot name sealed proof bundle"))?;
        Ok(alias)
    }

    fn path(&self) -> PathBuf {
        parent_path(&self.0.file).join("bundle.jsonl")
    }
}

#[cfg(target_os = "linux")]
impl Drop for BundleAlias {
    fn drop(&mut self) {
        unsafe { libc::unlinkat(self.0.file.as_raw_fd(), c"bundle.jsonl".as_ptr(), 0) };
        if self.0.check().is_ok() {
            let _ = std::fs::remove_dir(&self.0.path);
        }
    }
}

fn output(mut stream: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut stream).take(LIMIT + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn collect_verifier(mut child: Child, timeout: Duration) -> Result<Vec<u8>, LoadError> {
    #[cfg(not(windows))]
    let process_group = child.id() as libc::pid_t;
    let stdout = child.stdout.take().expect("piped verifier stdout");
    let stderr = child.stderr.take().expect("piped verifier stderr");
    let out = std::thread::spawn(move || output(stdout));
    let err = std::thread::spawn(move || output(stderr));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            #[cfg(all(test, windows))]
            Err(error) => panic!("verifier poll failed: {error}"),
            _ => {
                // Descendants must not retain the pipes beyond the verifier deadline.
                #[cfg(not(windows))]
                {
                    unsafe { libc::kill(-process_group, libc::SIGKILL) };
                    let _ = child.wait();
                }
                break None;
            }
        }
    };
    #[cfg(not(windows))]
    unsafe {
        libc::kill(-process_group, libc::SIGKILL)
    };
    #[cfg(windows)]
    child.stop();
    let stdout = out
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| failure("verifier output failed"))?;
    let stderr = err
        .join()
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| failure("verifier diagnostics failed"))?;
    #[cfg(all(test, windows))]
    windows::tests::observe(status, stdout.len() as u64, &stderr);
    if status.is_none_or(|s| !s.success())
        || stdout.len() as u64 > LIMIT
        || stderr.len() as u64 > LIMIT
    {
        return Err(failure(
            "offline signature verification failed or timed out",
        ));
    }
    Ok(stdout)
}

pub(crate) fn verify_index_statement(
    bytes: &[u8],
    bundle: &[u8],
    domain: &str,
    source: &Source,
    signer: &Signer,
    policy_sha256: &str,
) -> Result<InputPin, LoadError> {
    let policy: Value = serde_json::from_str(POLICY).expect("compiled policy");
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| failure("invalid signed index statement"))?;
    if domain != "cm.mod-index.v1"
        || value["domain"] != domain
        || value["schema_version"] != 1
        || crate::config::json_bytes(&value) != bytes
        || Some(source.repository.as_str()) != policy["source_repository"].as_str()
        || Some(source.repository_id) != policy["source_repository_id"].as_u64()
        || !sha(&source.sha, 40)
        || Some(signer.repository.as_str()) != policy["builder_repository"].as_str()
        || Some(signer.repository_id) != policy["builder_repository_id"].as_u64()
        || Some(signer.workflow.as_str()) != policy["workflow"].as_str()
        || !sha(&signer.workflow_sha, 40)
        || signer.run_id == 0
        || signer.attempt == 0
        || policy_sha256 != loader::hash(POLICY.as_bytes())
    {
        return Err(failure(
            "index statement violates the fixed distribution policy",
        ));
    }
    verify_signature(bytes, bundle, signer)
}

fn verify_signature(bytes: &[u8], bundle: &[u8], signer: &Signer) -> Result<InputPin, LoadError> {
    if bundle.is_empty() || bundle.len() as u64 > LIMIT {
        return Err(failure("missing or oversized proof bundle"));
    }
    let executable = loader::current_executable().map_err(|_| failure("missing Host identity"))?;
    let root = executable
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| failure("missing Host package"))?;
    let verifier_name = if cfg!(windows) {
        "codex-resources/gh.exe"
    } else {
        "codex-resources/gh"
    };
    let (helper, pin) = loader::read_input(&root.join(verifier_name), 128 * 1024 * 1024)
        .map_err(|_| failure("missing trusted verifier"))?;
    if option_env!("CM_DISTRIBUTION_GH_SHA256") != Some(pin.sha256()) {
        return Err(failure("verifier differs from the compiled Host pin"));
    }
    // Reuse sealed snapshots so exec and verifier inputs cannot reopen replaced candidate bytes.
    let helper = loader::sealed_named_snapshot(&helper, c"cm-distribution-verifier")
        .map_err(|_| failure("cannot pin verifier"))?;
    let subject = loader::sealed_snapshot(bytes).map_err(|_| failure("cannot pin receipt"))?;
    let bundle = loader::sealed_named_snapshot(bundle, c"cm-distribution-bundle")
        .map_err(|_| failure("cannot pin bundle"))?;
    let roots = loader::sealed_snapshot(ROOT).map_err(|_| failure("cannot pin roots"))?;
    #[cfg(target_os = "linux")]
    let bundle_alias = BundleAlias::new(&bundle)?;
    #[cfg(target_os = "linux")]
    let bundle_path = bundle_alias.path();
    #[cfg(any(windows, target_os = "macos"))]
    let bundle_path = loader::snapshot_path(&bundle);
    let policy: Value = serde_json::from_str(POLICY).expect("compiled policy");
    let repository = policy["builder_repository"]
        .as_str()
        .expect("builder repository");
    let certificate =
        format!("https://github.com/{repository}/.github/workflows/build.yml@refs/heads/main");
    let mut command = Command::new(proof_path(&helper));
    command
        .args(["attestation", "verify"])
        .arg(proof_path(&subject))
        .arg("--bundle")
        .arg(bundle_path)
        .arg("--custom-trusted-root")
        .arg(proof_path(&roots))
        .args([
            "--repo",
            repository,
            "--cert-identity",
            &certificate,
            "--cert-oidc-issuer",
            "https://token.actions.githubusercontent.com",
            "--source-ref",
            "refs/heads/main",
            "--source-digest",
            &signer.workflow_sha,
            "--signer-digest",
            &signer.workflow_sha,
            "--deny-self-hosted-runners",
            "--format",
            "json",
        ])
        .env_clear()
        .env("PATH", "/nonexistent")
        .env("HOME", "/nonexistent")
        .env("GH_CONFIG_DIR", "/nonexistent")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_TELEMETRY", "disabled")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(not(windows))]
    let child = command.process_group(0).spawn();
    #[cfg(windows)]
    let child = windows::spawn(&command);
    let child = child.map_err(|_| failure("cannot start trusted verifier"))?;
    let stdout = collect_verifier(child, Duration::from_secs(20))?;
    verify_output(&stdout, bytes, signer)?;
    pin.revalidate()
        .map_err(|_| failure("trusted verifier input changed"))?;
    Ok(pin)
}

fn verify_output(stdout: &[u8], bytes: &[u8], signer: &Signer) -> Result<(), LoadError> {
    let policy: Value = serde_json::from_str(POLICY).expect("compiled policy");
    let results: Vec<Value> =
        serde_json::from_slice(stdout).map_err(|_| failure("invalid verifier output"))?;
    if results.is_empty() || results.len() > 8 {
        return Err(failure("unexpected verifier result count"));
    }
    let invocation = format!(
        "https://github.com/{}/actions/runs/{}/attempts/{}",
        policy["builder_repository"]
            .as_str()
            .expect("builder repository"),
        signer.run_id,
        signer.attempt
    );
    let subject = loader::hash(bytes);
    let repository_id = policy["builder_repository_id"]
        .as_u64()
        .expect("builder ID")
        .to_string();
    for row in results {
        let result = &row["verificationResult"];
        if result["signature"]["certificate"]["sourceRepositoryIdentifier"].as_str()
            != Some(repository_id.as_str())
            || result["verifiedTimestamps"]
                .as_array()
                .is_none_or(|v| v.is_empty())
            || result["statement"]["predicateType"] != "https://slsa.dev/provenance/v1"
            || result["statement"]["predicate"]["runDetails"]["metadata"]["invocationId"]
                != invocation
            || result["statement"]["subject"]
                .as_array()
                .is_none_or(|subjects| {
                    subjects.len() > 256
                        || !subjects.iter().any(|s| s["digest"]["sha256"] == subject)
                })
        {
            return Err(failure(
                "verified certificate, timestamp or subject violates policy",
            ));
        }
    }
    Ok(())
}

impl Proof {
    pub(crate) fn verify_archive(
        archive: &[u8],
        receipt_bytes: &[u8],
        bundle: &[u8],
    ) -> Result<InputPin, LoadError> {
        let parsed = receipt(receipt_bytes)?;
        if parsed.role != "mod"
            || parsed.artifact.archive_size != archive.len() as u64
            || parsed.artifact.archive_sha256 != loader::hash(archive)
        {
            return Err(failure("signed Mod archive identity differs"));
        }
        verify_signature(receipt_bytes, bundle, &parsed.signer)
    }

    pub(crate) fn capture(
        snapshot: &InstallationSnapshot,
        receipt_path: &Path,
        bundle_path: &Path,
    ) -> Result<(Self, Vec<InputPin>), LoadError> {
        let receipt_path =
            std::path::absolute(receipt_path).map_err(|_| failure("invalid receipt path"))?;
        let bundle_path =
            std::path::absolute(bundle_path).map_err(|_| failure("invalid bundle path"))?;
        let (receipt, receipt_pin) = loader::read_input(&receipt_path, 256 * 1024)
            .map_err(|_| failure("cannot read receipt"))?;
        let (bundle, bundle_pin) =
            loader::read_input(&bundle_path, LIMIT).map_err(|_| failure("cannot read bundle"))?;
        let proof = Self {
            object_sha256: snapshot.sha256.clone(),
            receipt: String::from_utf8(receipt).map_err(|_| failure("receipt must be UTF8"))?,
            bundle: String::from_utf8(bundle).map_err(|_| failure("bundle must be UTF8"))?,
        };
        let verifier_pin = proof.verify(snapshot)?;
        let mut pins = snapshot.pins.clone();
        pins.extend([receipt_pin, bundle_pin, verifier_pin]);
        Ok((proof, pins))
    }

    fn verify(&self, snapshot: &InstallationSnapshot) -> Result<InputPin, LoadError> {
        let parsed = receipt(self.receipt.as_bytes())?;
        let manifest = &snapshot.manifest;
        let binary = manifest
            .binary
            .as_ref()
            .ok_or_else(|| failure("receipt requires a native payload"))?;
        if parsed.role != "mod"
            || parsed.name != snapshot.id
            || parsed.version != manifest.version
            || self.object_sha256 != snapshot.sha256
            || parsed.artifact.object_sha256 != snapshot.sha256
            || parsed.artifact.manifest_sha256 != loader::hash(&snapshot.files["mod.toml"])
            || parsed.artifact.payload_sha256 != loader::hash(&snapshot.files[&binary.path])
            || snapshot.archive.as_ref().is_some_and(|(size, hash)| {
                parsed.artifact.archive_size != *size || parsed.artifact.archive_sha256 != *hash
            })
        {
            return Err(failure("receipt does not describe these exact Mod bytes"));
        }
        verify_signature(
            self.receipt.as_bytes(),
            self.bundle.as_bytes(),
            &parsed.signer,
        )
    }

    pub(crate) fn summary(&self) -> Value {
        json!({"status":"verified_provenance", "object_sha256":self.object_sha256,
            "receipt_sha256":loader::hash(self.receipt.as_bytes()),
            "bundle_sha256":loader::hash(self.bundle.as_bytes()), "native_sandbox":false})
    }
}

pub(crate) fn verify_generation(
    home: &Path,
    generation: &crate::profile::Generation,
) -> Result<Vec<InputPin>, LoadError> {
    let mut pins = Vec::new();
    for (id, proof) in &generation.provenance {
        if generation.installed.get(id) != Some(&proof.object_sha256) {
            return Err(failure("provenance association is stale"));
        }
        let path = crate::profile::object_path(home, &proof.object_sha256);
        let snapshot = loader::stored_snapshot(&path)?;
        pins.push(proof.verify(&snapshot)?);
        pins.extend(snapshot.pins);
    }
    Ok(pins)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn bundle_alias_keeps_sealed_bytes_and_cleans_up() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        let bytes = b"sealed bundle bytes";
        let bundle = loader::sealed_named_snapshot(bytes, c"cm-distribution-bundle").unwrap();
        let alias = BundleAlias::new(&bundle).unwrap();
        let path = alias.path();
        let directory = alias.0.path.clone();
        assert_eq!(path.extension().unwrap(), "jsonl");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|mut file| file.write_all(b"changed"))
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drop(alias);
        assert!(!path.exists());
        assert!(!directory.exists());
    }

    fn signer() -> Signer {
        let policy: Value = serde_json::from_str(POLICY).unwrap();
        Signer {
            repository: policy["builder_repository"].as_str().unwrap().into(),
            repository_id: policy["builder_repository_id"].as_u64().unwrap(),
            workflow: ".github/workflows/build.yml".into(),
            workflow_sha: "a".repeat(40),
            run_id: 1,
            attempt: 2,
        }
    }

    #[test]
    fn verifier_output_requires_all_verified_identity_fields() {
        let bytes = b"subject bytes";
        let authority = signer();
        let row = json!({"verificationResult": {
            "signature": {"certificate": {"sourceRepositoryIdentifier": authority.repository_id.to_string()}},
            "verifiedTimestamps": [{"type": "unit-parser-fixture"}],
            "statement": {"predicateType": "https://slsa.dev/provenance/v1",
                "predicate": {"runDetails": {"metadata": {"invocationId":
                    format!("https://github.com/{}/actions/runs/1/attempts/2", authority.repository)}}},
                "subject": [{"digest": {"sha256": loader::hash(bytes)}}]}}});
        assert!(
            verify_output(
                &serde_json::to_vec(&vec![row.clone()]).unwrap(),
                bytes,
                &signer()
            )
            .is_ok()
        );
        for pointer in [
            "/verificationResult/signature/certificate/sourceRepositoryIdentifier",
            "/verificationResult/verifiedTimestamps",
            "/verificationResult/statement/predicateType",
            "/verificationResult/statement/predicate/runDetails/metadata/invocationId",
            "/verificationResult/statement/subject",
        ] {
            let mut invalid = row.clone();
            *invalid.pointer_mut(pointer).unwrap() = Value::Null;
            assert!(
                verify_output(
                    &serde_json::to_vec(&vec![invalid]).unwrap(),
                    bytes,
                    &signer()
                )
                .is_err()
            );
        }
        for invalid in [
            b"{}".as_slice(),
            b"[]".as_slice(),
            b"[null]".as_slice(),
            b"truncated".as_slice(),
        ] {
            assert!(verify_output(invalid, bytes, &signer()).is_err());
        }
        for repository_id in [
            json!(if authority.repository_id == 1430833977 {
                "1451045850"
            } else {
                "1430833977"
            }),
            json!(authority.repository_id),
            json!(format!("0{}", authority.repository_id)),
        ] {
            let mut foreign = row.clone();
            foreign["verificationResult"]["signature"]["certificate"]["sourceRepositoryIdentifier"] =
                repository_id;
            assert!(
                verify_output(
                    &serde_json::to_vec(&vec![foreign]).unwrap(),
                    bytes,
                    &authority
                )
                .is_err()
            );
        }
        assert!(
            verify_output(
                &serde_json::to_vec(&vec![row; 9]).unwrap(),
                bytes,
                &signer()
            )
            .is_err()
        );
        assert!(verify_signature(bytes, b"", &signer()).is_err());
        assert!(verify_signature(bytes, &vec![0; LIMIT as usize + 1], &signer()).is_err());
    }

    #[test]
    #[cfg(not(windows))]
    fn verifier_failure_timeout_and_output_limits_fail_closed() {
        for script in [
            "printf rejected >&2; exit 3",
            "exec sleep 60",
            "sleep 60 & wait",
            "head -c 2097153 /dev/zero",
        ] {
            let child = Command::new("/bin/sh")
                .args(["-c", script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap();
            assert!(collect_verifier(child, Duration::from_millis(100)).is_err());
        }
    }

    #[test]
    fn noncanonical_duplicate_and_unknown_receipts_are_not_trusted() {
        for bytes in [
            br#"{"schema_version":1,"schema_version":1}"#.as_slice(),
            br#"{"schema_version":1,"unrecognized":true}"#.as_slice(),
            b"{}".as_slice(),
        ] {
            assert!(receipt(bytes).is_err());
        }
    }

    #[test]
    fn empty_legacy_generation_keeps_its_original_bytes() {
        let value = crate::profile::canonical(&crate::profile::Generation::default());
        assert!(!String::from_utf8(value).unwrap().contains("provenance"));
    }
}
