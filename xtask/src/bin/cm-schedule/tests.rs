use std::path::PathBuf;
use std::process::Command;
use std::sync::Barrier;

use serde_json::json;

use super::*;

mod development_efficiency;

const AT: &str = "2026-01-02T03:04:05Z";
const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CANDIDATE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const SHA256: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

const POLICY: &str = "version: 2
limits:
  active_default: 1
  active_independent: 2
  active_temporary: 3
  heavy_batches: 2
  product_reserve: 1
  awaiting_heavy_batches: 1
  integration_batches: 1
manual_only: [m1-99]
rules:
  - tasks: [m1-90/1.1]
    develop: 第一个任务
    integrate: 复核第一个任务
  - tasks: [m1-90/1.2, m1-90/1.3]
    needs: [m1-90/1.1]
    develop: 有独立输入
    integrate: 核对同一候选
  - tasks: [m1-90/4.1]
    needs: [m1-90/4.2]
    develop: 循环一
  - tasks: [m1-90/4.2]
    needs: [m1-90/4.1]
    develop: 循环二
  - tasks: [m1-90/5.1]
    needs: [m1-90/8.1]
    develop: 缺失前置
native_switch:
  requires: [m1-90/7.1]
release:
  requires: [m1-90/9.1]
";

const TASKS: &str = "# Tasks

- [x] 1.1 已核对
- [ ] 1.2 第二项
- [ ] 1.3 第三项
- [ ] 4.1 循环一
- [ ] 4.2 循环二
- [ ] 5.1 缺少前置
- [ ] 6.1 缺少映射
";

struct Fixture {
    dir: tempfile::TempDir,
    root: Root,
}

impl Fixture {
    fn new(mode: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path();
        let scheduling = plan.join("openspec/scheduling");
        fs::create_dir_all(scheduling.join("history")).unwrap();
        fs::create_dir_all(plan.join("openspec/changes/m1-90-fixture")).unwrap();
        fs::write(scheduling.join("dependencies.yaml"), POLICY).unwrap();
        fs::write(plan.join("openspec/changes/m1-90-fixture/tasks.md"), TASKS).unwrap();
        fs::write(scheduling.join("state.json"), json!({
            "revision": 17, "mode": mode, "coordinator": if mode == "paused" { Value::Null } else { json!("session-a") },
            "reconcile_required": mode == "paused", "updated_at": AT, "repo": "fixture/cm",
            "tasks": {}, "batches": {}, "integration": null, "legacy": {"unknown_field": "keep"}
        }).to_string()).unwrap();
        fs::write(
            scheduling.join("history/events.jsonl"),
            format!(
                "{}\n",
                json!({"revision":17, "at":AT, "mode":mode, "event":"legacy", "note":"原说明"})
            ),
        )
        .unwrap();
        fs::write(
            scheduling.join("dashboard.md"),
            "# 看板\n\n修订 17 · 留存旧记录\n",
        )
        .unwrap();
        Self {
            root: Root::open(dir.path()).unwrap(),
            dir,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("openspec/scheduling").join(name)
    }

    fn change(&self, edit: impl FnOnce(&mut Value)) {
        let mut state = self.root.snapshot().unwrap().state;
        edit(&mut state);
        fs::write(self.path("state.json"), state.to_string()).unwrap();
    }

    fn write(&self, revision: u64, id: &str, action: Value) -> Result<Value> {
        record(&self.root, record_input(revision, id, action), |_| Ok(()))
    }

    fn hash(&self, name: &str) -> String {
        digest(&fs::read(self.path(name)).unwrap())
    }

    fn check(&self, claim: &Claim) -> Value {
        let work = Worktree::inspect(&self.root.planning, claim).unwrap();
        Policy::load(&self.root.dependencies)
            .unwrap()
            .check(
                &self.root.planning,
                &task_index(&self.root.planning).unwrap(),
                &self.root.snapshot().unwrap().state,
                claim,
                &work,
            )
            .unwrap()
    }
}

fn record_input(revision: u64, id: &str, action: Value) -> Record {
    let mut input = json!({"revision": revision, "coordinator": "session-a", "id": id, "at": AT});
    input
        .as_object_mut()
        .unwrap()
        .extend(action.as_object().unwrap().clone());
    serde_json::from_value(input).unwrap()
}

fn repo(fixture: &Fixture) -> (PathBuf, String) {
    let root = fixture.dir.path().join("repo");
    fs::create_dir(&root).unwrap();
    for args in [
        vec!["init", "-b", "fixture"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec![
            "remote",
            "add",
            "origin",
            "https://github.com/fixture/cm.git",
        ],
        vec![
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "baseline",
        ],
    ] {
        scope::git(&root, &args).unwrap();
    }
    let head = scope::git(&root, &["rev-parse", "HEAD"]).unwrap();
    (root, head)
}

fn owner_worktree(repo: &Path) {
    scope::git(repo, &["worktree", "add", "-b", "owner", "../owner-repo"]).unwrap();
}

fn claim(task: &str, base: &str, paths: &[&str]) -> Claim {
    serde_json::from_value(
        json!({"task": task, "repo":"fixture/cm", "worktree":"repo", "branch":"fixture",
        "base":base, "paths":paths, "interfaces":[]}),
    )
    .unwrap()
}

fn intent() -> Value {
    json!({"repo":"fixture/cm", "base":BASE, "candidate":CANDIDATE,
        "target":{"kind":"workflow", "workflow":"fixture.yml", "tested":MERGE, "batch":"set-a", "automatic":true}})
}

fn job(attempt: u32, id: u64, platform: &str, started: bool, status: &str, end: bool) -> Value {
    json!({"operation":"workflow-one", "observed":intent(), "reference":{
        "kind":"job", "run":100, "attempt":attempt, "job":id, "platform":platform, "arch":"x64",
        "started":started, "status":status, "run_complete":end, "secret":"fixture-secret",
        "artifacts": if status == "passed" { json!([{"id":101+id,"sha256":SHA256,"token":"fixture-secret"}]) } else { json!([]) }
    }})
}

#[test]
fn legacy_summary_preserves_all_inputs() {
    let fixture = Fixture::new("paused");
    let v1 = POLICY
        .replacen("version: 2", "version: 1", 1)
        .lines()
        .filter(|line| !line.contains("active_") && !line.contains("awaiting_heavy_batches"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(fixture.path("dependencies.yaml"), v1).unwrap();
    fixture.change(|state| {
        state["tasks"]["m1-90/1.2"] =
            json!({"owner":"old", "paths":["generated"], "phase":"blocked"})
    });
    let paths = [
        "state.json",
        "history/events.jsonl",
        "dashboard.md",
        "dependencies.yaml",
    ];
    let before = paths.map(|path| {
        (
            fixture.hash(path),
            fs::metadata(fixture.path(path))
                .unwrap()
                .modified()
                .unwrap(),
        )
    });
    let first = summary(&fixture.root, Some(16)).unwrap();
    assert_eq!(first, summary(&fixture.root, Some(16)).unwrap());
    assert_eq!(
        before,
        paths.map(|path| (
            fixture.hash(path),
            fs::metadata(fixture.path(path))
                .unwrap()
                .modified()
                .unwrap()
        ))
    );
    assert_eq!(first["mode"], "paused");
    assert_eq!(first["revision"], 17);
    assert_eq!(first["updated_at"], AT);
    assert_eq!(first["reconcile_required"], true);
    assert_eq!(first["occupied"][0]["owner"], "old");
    assert_eq!(first["policy_version"], 1);
    assert!(!fixture.root.locked());
}

#[test]
fn check_uses_original_task_ids_and_limits_conflicts() {
    let fixture = Fixture::new("paused");
    let (repo, base) = repo(&fixture);
    owner_worktree(&repo);
    let tasks = fixture
        .dir
        .path()
        .join("openspec/changes/m1-90-fixture/tasks.md");
    fs::write(tasks, TASKS.lines().rev().collect::<Vec<_>>().join("\n")).unwrap();
    fixture.change(|state| {
        state["tasks"]["m1-90/1.1"] = json!({"owner":"old", "worktree":"owner-repo", "phase":"blocked",
            "paths":["generated"], "interfaces":["fixture.api"]});
        state["tasks"]["m1-91/1.1"] = json!({"owner":"other", "repo":"fixture/other", "paths":["other"]});
    });
    let mut request = claim("m1-90/1.2", &base, &["generated/maps/tool.lock"]);
    let result = fixture.check(&request);
    assert_eq!(result["allowed"], false);
    assert_eq!(result["conflicts"][0]["task"], "m1-90/1.1");
    request.paths = vec!["other".into()];
    assert_eq!(fixture.check(&request)["allowed"], true);
    fixture.change(|state| state["tasks"]["m1-90/1.1"]["worktree"] = json!("repo"));
    assert_eq!(
        fixture.check(&request)["conflicts"][0]["same_worktree"],
        true
    );
    fixture.change(|state| state["tasks"]["m1-90/1.1"]["worktree"] = json!("owner-repo"));
    request.interfaces = vec!["fixture.api".into()];
    assert_eq!(
        fixture.check(&request)["conflicts"][0]["interfaces"],
        json!(["fixture.api"])
    );
    request.read_only = true;
    assert_eq!(fixture.check(&request)["allowed"], true);
    request.read_only = false;
    request.interfaces.clear();
    request.stage = Stage::NativeSwitch;
    assert!(
        fixture.check(&request)["blockers"]
            .to_string()
            .contains("m1-90/7.1")
    );
    request.stage = Stage::Develop;
    for (id, reason) in [
        ("m1-90/4.1", "循环"),
        ("m1-90/5.1", "前置 m1-90/8.1"),
        ("m1-90/6.1", "映射"),
    ] {
        request.task = id.into();
        assert!(
            fixture.check(&request)["blockers"]
                .to_string()
                .contains(reason)
        );
    }
    request.task = "m1-90/1.3".into();
    assert_eq!(fixture.check(&request)["allowed"], true);
    fs::write(
        fixture
            .dir
            .path()
            .join("openspec/changes/m1-90-fixture/tasks.md"),
        TASKS.replace("- [x] 1.1 已核对\n", ""),
    )
    .unwrap();
    assert!(
        fixture.check(&request)["blockers"]
            .to_string()
            .contains("前置 m1-90/1.1")
    );
    request.repo = "fixture/foreign".into();
    assert!(Worktree::inspect(&fixture.root.planning, &request).is_err());
}

#[test]
#[cfg(windows)]
fn windows_paths_use_same_overlap_policy() {
    let fixture = Fixture::new("paused");
    let (repo, base) = repo(&fixture);
    owner_worktree(&repo);
    let target = repo.join("Generated");
    fs::create_dir(&target).unwrap();
    let alias = repo.join("Alias");
    let status = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&alias)
        .arg(&target)
        .status()
        .unwrap();
    assert!(status.success());
    fixture.change(|state| state["tasks"]["m1-90/1.1"] = json!({
        "phase":"blocked", "owner":"old", "worktree":"owner-repo", "paths":["Generated/abi.json"],
        "interfaces":["example.api"]
    }));
    for [path] in [[r"generated\ABI.JSON"], ["Alias/abi.json"], ["Generated"]] {
        let result = fixture.check(&claim("m1-90/1.2", &base, &[path]));
        assert_eq!(
            result["conflicts"][0]["paths"],
            json!(["Generated/abi.json"])
        );
    }
    let mut request = claim("m1-90/1.2", &base, &["Generated-next/abi.json"]);
    assert_eq!(fixture.check(&request)["allowed"], true);
    request.interfaces.push("example.api".into());
    assert_eq!(fixture.check(&request)["allowed"], false);
}

#[test]
fn capacity_counts_automatic_reserved_and_waiting_batches_once() {
    let fixture = Fixture::new("running");
    let (_, base) = repo(&fixture);
    fixture.change(|state| {
        state["batches"] = json!({
            "reserve": {"batch_id":"same", "head":base, "weight":"heavy", "phase":"reserved", "product":false},
            "observed": {"batch_id":"same", "head":base, "weight":"heavy", "phase":"running", "product":false},
            "waiting": {"head":base, "weight":"heavy", "phase":"queued", "product":false}
        });
    });
    let mut request = claim("m1-90/1.2", &base, &["worker"]);
    request.batch = Some(scope::Batch {
        id: "product".into(),
        product: true,
    });
    let result = fixture.check(&request);
    assert_eq!(result["capacity"]["active"], json!(["same"]));
    assert_eq!(result["reservation"], "reserved");
    fixture.change(|state| {
        state["batches"]["auto"] =
            json!({"head":base, "weight":"heavy", "phase":"auto", "product":true})
    });
    assert_eq!(fixture.check(&request)["reservation"], "blocked");
    request.batch = None;
    assert_eq!(fixture.check(&request)["allowed"], true);
    let snapshot = summary(&fixture.root, None).unwrap();
    assert_eq!(snapshot["capacity"]["waiting"], json!(["waiting"]));
    assert_eq!(snapshot, summary(&fixture.root, None).unwrap());
}

#[test]
fn candidate_handoff_rebinds_head_and_waits_for_capacity() {
    let fixture = Fixture::new("running");
    let (repo, base) = repo(&fixture);
    fixture.change(|state| {
        state["batches"]["prior"] = json!({
            "weight":"heavy","phase":"running","product":false, "head":base
        })
    });
    let mut request = claim("m1-90/1.2", &base, &["generated"]);
    request.batch = Some(scope::Batch {
        id: "next".into(),
        product: false,
    });
    fixture
        .write(
            17,
            "claim",
            json!({"action":"claim","claim":request,"owner":"worker-a"}),
        )
        .unwrap();
    assert_eq!(
        fixture.root.snapshot().unwrap().state["batches"]["next"]["phase"],
        "queued"
    );
    scope::git(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "candidate",
        ],
    )
    .unwrap();
    let head = scope::git(&repo, &["rev-parse", "HEAD"]).unwrap();
    let handoff =
        json!({"action":"handoff","task":"m1-90/1.2","owner":"worker-a","candidate":head});
    fixture.write(18, "handoff", handoff).unwrap();
    let snapshot = fixture.root.snapshot().unwrap();
    assert_eq!(snapshot.state["tasks"]["m1-90/1.2"]["phase"], "awaiting_ci");
    assert_eq!(snapshot.state["batches"]["next"]["head"], head);
    let dispatch = json!({"action":"intent", "intent":{"repo":"fixture/cm","base":base,"candidate":head,
        "target":{"kind":"workflow","workflow":"fixture.yml","tested":head,"batch":"next","automatic":true}}});
    assert!(fixture.write(19, "dispatch", dispatch.clone()).is_err());
    fixture.change(|state| state["batches"]["prior"]["phase"] = json!("completed"));
    fixture.write(19, "dispatch", dispatch).unwrap();
    fixture
        .write(
            20,
            "release",
            json!({"action":"handoff","task":"m1-90/1.2","owner":"worker-a"}),
        )
        .unwrap();
    let snapshot = fixture.root.snapshot().unwrap();
    assert_eq!(snapshot.state["batches"]["next"]["phase"], "auto");
    assert_eq!(snapshot.ledger.pending(), vec!["dispatch"]);
}

#[test]
fn concurrent_claims_increment_once_and_preserve_foreign_lock() {
    let fixture = Fixture::new("running");
    let (_, base) = repo(&fixture);
    let lock = fixture.path(".write-lock");
    fs::write(&lock, "old writer").unwrap();
    assert!(
        fixture
            .write(17, "pause", json!({"action":"pause"}))
            .is_err()
    );
    assert_eq!(fs::read_to_string(&lock).unwrap(), "old writer");
    fs::remove_file(&lock).unwrap();
    let gate = Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let handles = [("m1-90/1.2", "a"), ("m1-90/1.3", "b")].map(|(id, file)| {
            let fixture = &fixture;
            let gate = &gate;
            let base = &base;
            scope.spawn(move || {
                gate.wait();
                fixture
                    .write(
                        17,
                        file,
                        json!({"action":"claim","claim":claim(id, base, &[file])}),
                    )
                    .is_ok()
            })
        });
        handles.map(|handle| handle.join().unwrap())
    });
    assert_eq!(results.into_iter().filter(|passed| *passed).count(), 1);
    let snapshot = fixture.root.snapshot().unwrap();
    assert_eq!(snapshot.revision().unwrap(), 18);
    assert_eq!(snapshot.history.len(), 2);
    assert_eq!(object(&snapshot.state, "tasks").unwrap().len(), 1);
    assert_eq!(snapshot.dashboard_revision(), Some(18));
    assert!(!lock.exists());
}

#[test]
fn interruption_child() {
    if let Some(root) = std::env::var_os("CM_SCHEDULE_TEST_CRASH_ROOT") {
        let root = Root::open(Path::new(&root)).unwrap();
        let _ = record(
            &root,
            record_input(17, "pause", json!({"action":"pause"})),
            |point| {
                if point == "after_state" {
                    std::process::exit(19);
                }
                Ok(())
            },
        );
        panic!("未到达中断注入点");
    }
}

#[test]
fn interrupted_files_repair_once_and_ambiguity_stays_read_only() {
    for (point, revision, event_missing, dashboard_stale) in [
        ("before_state", 17, false, false),
        ("after_state", 18, true, true),
        ("after_event", 18, false, true),
    ] {
        let fixture = Fixture::new("running");
        assert!(
            record(
                &fixture.root,
                record_input(17, "pause", json!({"action":"pause"})),
                |stage| {
                    if stage == point {
                        Err("注入中断".into())
                    } else {
                        Ok(())
                    }
                }
            )
            .is_err()
        );
        let input = || Reconcile {
            coordinator: Some("session-a".into()),
            revision: Some(revision),
            receipts: vec![],
        };
        let preview = reconcile(&fixture.root, input(), false).unwrap();
        assert_eq!(preview["event_missing"], event_missing);
        assert_eq!(preview["dashboard_stale"], dashboard_stale);
        let repaired = reconcile(&fixture.root, input(), true).unwrap();
        assert_eq!(
            repaired["performed"],
            json!({"event":event_missing,"dashboard":dashboard_stale})
        );
        let event_hash = fixture.hash("history/events.jsonl");
        assert_eq!(
            reconcile(&fixture.root, input(), true).unwrap()["performed"],
            json!({"event":false,"dashboard":false})
        );
        assert_eq!(event_hash, fixture.hash("history/events.jsonl"));
        assert_eq!(
            fixture.root.snapshot().unwrap().revision().unwrap(),
            revision
        );
    }
    let fixture = Fixture::new("running");
    fs::write(
        fixture.path("history/events.jsonl"),
        "{\"revision\":17}\n{\"revision\":",
    )
    .unwrap();
    let before = fixture.hash("history/events.jsonl");
    assert!(reconcile(&fixture.root, Reconcile::default(), false).is_err());
    assert!(
        fixture
            .write(17, "pause", json!({"action":"pause"}))
            .is_err()
    );
    assert_eq!(fixture.hash("history/events.jsonl"), before);
}

#[test]
fn process_exit_preserves_owner_token_and_transaction() {
    let fixture = Fixture::new("running");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::interruption_child"])
        .env("CM_SCHEDULE_TEST_CRASH_ROOT", fixture.dir.path())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert_eq!(child.wait().unwrap().code(), Some(19));
    assert_eq!(fixture.root.snapshot().unwrap().revision().unwrap(), 18);
    let lock = fixture.path(".write-lock");
    let token = fs::read_to_string(&lock).unwrap();
    assert!(token.starts_with(&format!("cm-schedule/v1 session-a {pid} ")));
    let input = || Reconcile {
        coordinator: Some("session-a".into()),
        revision: Some(18),
        receipts: vec![],
    };
    assert!(reconcile(&fixture.root, input(), true).is_err());
    assert_eq!(fs::read_to_string(&lock).unwrap(), token);
    // 子进程退出及锁令牌均已核对，模拟调度者确认后的停写交接。
    fs::remove_file(&lock).unwrap();
    assert_eq!(
        reconcile(&fixture.root, input(), true).unwrap()["performed"],
        json!({"event":true,"dashboard":true})
    );
}

#[cfg(windows)]
#[test]
fn windows_open_file_blocks_replace_without_changing_original() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = Fixture::new("running");
    let names = ["state.json", "history/events.jsonl", "dashboard.md"];
    let before = names.map(|name| fixture.hash(name));
    let holder = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(fixture.path("state.json"))
        .unwrap();
    assert!(
        fixture
            .write(17, "pause", json!({"action":"pause"}))
            .is_err()
    );
    assert_eq!(before, names.map(|name| fixture.hash(name)));
    assert!(!fixture.root.locked());
    drop(holder);
    assert_eq!(
        fixture
            .write(17, "pause", json!({"action":"pause"}))
            .unwrap()["revision"],
        18
    );
}

#[test]
fn receipt_provenance_and_attempts_preserve_failure_with_no_redispatch() {
    let fixture = Fixture::new("running");
    fixture.change(|state| {
        state["batches"]["set-a"] =
            json!({"phase":"reserved","weight":"heavy","repo":"fixture/cm","head":CANDIDATE})
    });
    assert!(
        fixture
            .write(
                17,
                "workflow-one",
                json!({"action":"receipt","receipt":job(1, 10, "linux", false, "queued", false)})
            )
            .is_err()
    );
    assert_eq!(
        fixture
            .write(
                17,
                "workflow-one",
                json!({"action":"intent","intent":intent()})
            )
            .unwrap()["revision"],
        18
    );
    assert_eq!(
        fixture.root.snapshot().unwrap().state["batches"]["set-a"]["phase"],
        "auto"
    );
    assert!(
        fixture
            .write(
                18,
                "workflow-one",
                json!({"action":"failure","code":"unconfirmed"})
            )
            .is_ok()
    );
    let queued = job(1, 10, "linux", false, "queued", false);
    assert!(
        fixture
            .write(
                19,
                "workflow-one",
                json!({"action":"receipt","receipt":queued})
            )
            .is_ok()
    );
    let mut repeated = record_input(
        20,
        "workflow-one",
        json!({"action":"receipt","receipt":queued}),
    );
    repeated.at = "2026-01-02T03:05:05Z".into();
    let state = fixture.hash("state.json");
    let dashboard = fixture.hash("dashboard.md");
    assert_eq!(
        record(&fixture.root, repeated, |_| Ok(())).unwrap()["applied"],
        false
    );
    assert_eq!(fixture.hash("state.json"), state);
    assert_eq!(fixture.hash("dashboard.md"), dashboard);
    let missing = job(1, 10, "linux", false, "not_started", true);
    assert!(
        fixture
            .write(
                20,
                "workflow-one",
                json!({"action":"receipt","receipt":missing})
            )
            .is_ok()
    );
    let mut forged = job(2, 11, "linux", true, "passed", true);
    forged["observed"]["repo"] = json!("fixture/forged");
    assert!(
        fixture
            .write(
                21,
                "workflow-one",
                json!({"action":"receipt","receipt":forged})
            )
            .is_err()
    );
    let passed = job(2, 11, "linux", true, "passed", true);
    assert!(
        fixture
            .write(
                21,
                "workflow-one",
                json!({"action":"receipt","receipt":passed})
            )
            .is_ok()
    );
    let evidence = summary(&fixture.root, None).unwrap()["evidence"].clone();
    assert_eq!(evidence[0]["reference"]["attempt"], 2);
    assert_eq!(evidence[1]["reference"]["status"], "not_started");
    assert_eq!(
        fixture.root.snapshot().unwrap().ledger.failures["workflow-one"],
        "unconfirmed"
    );
    assert!(
        !fs::read_to_string(fixture.path("state.json"))
            .unwrap()
            .contains("fixture-secret")
    );
    assert!(
        fixture
            .write(
                22,
                "close-batch",
                json!({"action":"finish_batch","batch":"set-a"})
            )
            .is_ok()
    );
    assert_eq!(
        capacity(
            &fixture.root.snapshot().unwrap().state,
            &Policy::load(&fixture.root.dependencies).unwrap().limits
        )
        .map(|value| json!(value)["active"].clone())
        .unwrap(),
        json!([])
    );
    assert_eq!(
        fs::read_to_string(
            fixture
                .dir
                .path()
                .join("openspec/changes/m1-90-fixture/tasks.md")
        )
        .unwrap(),
        TASKS
    );
}

#[test]
fn reconcile_recovers_a_draft_pr_only_after_matching_observation() {
    let fixture = Fixture::new("running");
    let intent = json!({"repo":"fixture/cm","base":BASE,"candidate":CANDIDATE,
        "target":{"kind":"draft_pr","branch":"validation/fixture"}});
    fixture
        .write(17, "draft-a", json!({"action":"intent","intent":intent}))
        .unwrap();
    let row = |number| {
        json!({"operation":"draft-a", "observed":intent,
        "reference":{"kind":"draft_pr", "number":number, "draft":true}, "body":"token=fixture-secret"})
    };
    let read = |rows: Vec<Value>| {
        reconcile(
            &fixture.root,
            Reconcile {
                receipts: rows
                    .into_iter()
                    .map(|row| serde_json::from_value(row).unwrap())
                    .collect(),
                ..Reconcile::default()
            },
            false,
        )
        .unwrap()
    };
    assert_eq!(read(vec![])["pending_operations"], json!(["draft-a"]));
    assert_eq!(read(vec![row(32), row(33)])["proposed_receipts"], json!([]));
    let proposed = read(vec![row(32), row(32)]);
    assert_eq!(proposed["proposed_receipts"].as_array().unwrap().len(), 1);
    assert_eq!(fixture.root.snapshot().unwrap().revision().unwrap(), 18);
    fixture
        .write(
            18,
            "draft-a",
            json!({"action":"receipt","receipt":proposed["proposed_receipts"][0]}),
        )
        .unwrap();
    assert_eq!(read(vec![row(32)])["proposed_receipts"], json!([]));
    assert_eq!(fixture.root.snapshot().unwrap().revision().unwrap(), 19);
}

#[test]
fn isolated_cli_claim_pause_resume_and_reopen_legacy_checkpoint() {
    let fixture = Fixture::new("paused");
    let (_, base) = repo(&fixture);
    let summary = |command: &str| {
        run(&[
            "--root".into(),
            fixture.dir.path().display().to_string(),
            command.into(),
        ])
        .unwrap()
    };
    assert_eq!(summary("summary")["mode"], "paused");
    assert!(
        fixture
            .write(17, "resume", json!({"action":"resume","confirmed":false}))
            .is_err()
    );
    fixture
        .write(17, "resume", json!({"action":"resume","confirmed":true}))
        .unwrap();
    assert_eq!(summary("summary")["mode"], "reconciling");
    assert!(
        fixture
            .write(
                18,
                "claim",
                json!({"action":"claim","claim":claim("m1-90/1.2", &base, &["abi"])})
            )
            .is_err()
    );
    assert_eq!(summary("reconcile")["worktrees"], json!([]));
    fixture
        .write(
            18,
            "confirm",
            json!({"action":"confirm_reconciled","confirmed":true}),
        )
        .unwrap();
    fixture
        .write(
            19,
            "claim",
            json!({"action":"claim","claim":claim("m1-90/1.2", &base, &["abi"])}),
        )
        .unwrap();
    fixture
        .write(20, "pause", json!({"action":"pause"}))
        .unwrap();
    let snapshot = fixture.root.snapshot().unwrap();
    assert_eq!(snapshot.state["tasks"]["m1-90/1.2"]["phase"], "claimed");
    assert_eq!(snapshot.state["legacy"]["unknown_field"], "keep");
    assert_eq!(snapshot.history.first().unwrap()["note"], "原说明");
    assert!(
        fs::read_to_string(fixture.path("dashboard.md"))
            .unwrap()
            .contains("留存旧记录")
    );
    assert!(
        fixture
            .write(
                17,
                "resume-other",
                json!({"action":"resume","confirmed":true})
            )
            .is_err()
    );
    assert_eq!(summary("summary")["revision"], 21);

    // 回退入口沿用当前持久记录与修订号，保留工具写入的历史。
    assert_eq!(summary("reconcile")["pending_operations"], json!([]));
    let lock = fixture.root.acquire("legacy").unwrap();
    fixture.change(|state| state["revision"] = json!(22));
    let path = fixture.path("history/events.jsonl");
    let old_history = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("{old_history}{{\"revision\":22,\"event\":\"legacy_checkpoint\"}}\n"),
    )
    .unwrap();
    let board = fixture.path("dashboard.md");
    let body = fs::read_to_string(&board)
        .unwrap()
        .replacen("修订 21", "修订 22", 1);
    fs::write(board, body).unwrap();
    drop(lock);
    assert_eq!(summary("reconcile")["event_missing"], false);
    assert_eq!(summary("summary")["revision"], 22);
}
