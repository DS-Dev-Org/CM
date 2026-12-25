"""M1-15 2.3. Run only in the credential-free hosted scratch tree."""

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import runpy
import subprocess

SCRIPT = Path(__file__).resolve()
ROOT = Path.cwd()
REPORT = ROOT.parent / "fault-coverage.json"
ABI = "c_layout", "c_header_matches_each_rust_field"
MAJOR = "cm_runtime", "manifest::tests::exact_host_and_abi_are_checked_without_native_loading"
LOAD = "runtime", "security::registration_and_abi_failures_never_enable_a_mod"
REF = "xtask", "ci::cache::tests::selects_only_the_older_snapshots_in_the_same_worker_ref_and_line"
SAVE = "xtask", "ci::cache::tests::cache_step_success_requires_a_visible_entry"
STORE = "store", "five_cached_mods_isolate_one_corrupt_library"
OFF = "runtime", "composition_resolves_order_conflicts_cycles_and_disabled_mods"
PLAN = "cm_runtime", "plan::tests::compatible_contributions_resolve_together_and_disabled_mods_stay_inert"
STATE = "cm_runtime", "state::tests::checkpoint_binding_and_data_corruption_are_rejected_before_publication"
DISPATCH = "runtime", "native_dispatch_and_first_completion"


def rejected(reason, stage="registration", events="entry"):
    code = "compatibility" if stage == "preflight" else stage
    native = "true" if events else "false"
    failed = "true" if reason == "status" else "false"
    return f"stage={stage} code={code} reason={reason} native={native} failed_status={failed} events={events}"


# The last two values are assertions on the measured results, never the classifier.
# family, test, input, fault, original observation, changed observation, original, replacement
CASES = [
    ("abi", ABI, "CellStyle", "offsets",
     "stage=layout code=correct type_ok=true events=",
     "stage=layout code=swapped type_ok=true events=", "hit", "miss"),
    ("abi", MAJOR, "format-4", "major",
     "stage=manifest code=compat.abi native=false events=",
     "stage=manifest code=accepted native=false events=", "hit", "miss"),
    ("abi", LOAD, "wrong-abi", "major", rejected("cm_api", "preflight", ""),
     rejected("cm_api", "preflight", ""), "miss", "miss"),
    ("abi", LOAD, "abi-major", "major", rejected("compat.abi", "preflight", ""),
     "stage=loaded code=accepted events=entry", "hit", "hit"),
    ("abi", LOAD, "short", "table", rejected("struct_size"), rejected("dispatch"), "hit", "miss"),
    ("abi", LOAD, "invalid", "registration", rejected("invalid"), rejected("missing"), "hit", "miss"),
    ("abi", LOAD, "init-fail", "entry", rejected("status"), rejected("null_table"), "hit", "miss"),
    ("abi", LOAD, "load-error", "on-load", rejected("on_load", "on_load", "entry,load"),
     "stage=loaded code=accepted events=entry", "hit", "hit"),
    ("cache", REF, "foreign-ref", "cache-ref",
     "stage=prune_plan code=selected count=2 foreign_ref=false events=",
     "stage=prune_plan code=selected count=3 foreign_ref=true events=", "hit", "miss"),
    ("cache", SAVE, "absent-entry", "visibility",
     "stage=save code=error visible=false events=",
     "stage=save code=saved visible=false events=", "hit", "miss"),
    ("cache", STORE, "third", "cached-file",
     "stage=preflight code=input_drift native=false sha256=true disabled=true survivors=fifth,first,fourth,second events=entry,entry,entry,entry",
     "stage=preflight code=input_drift native=false sha256=false disabled=true survivors=fifth,first,fourth,second events=entry,entry,entry,entry",
     "hit", "miss"),
    ("disabled", OFF, "empty", "reenable",
     "stage=dispatch code=UnknownTarget candidates=3 mods=0 initialized=0 events=entry,entry,off",
     "stage=dispatch code=echo candidates=3 mods=1 initialized=1 events=entry,entry,off,entry", "hit", "hit"),
    ("disabled", OFF, "empty", "forget",
     "stage=dispatch code=UnknownTarget candidates=3 mods=0 initialized=0 events=entry,entry,off",
     "stage=dispatch code=UnknownTarget candidates=0 mods=0 initialized=0 events=entry,entry,off", "miss", "hit"),
    ("integrity", STATE, "generation", "generation",
     "stage=preflight code=state_checkpoint reason=binding unchanged=true current=false events=",
     "stage=restored code=accepted reason=none unchanged=false current=false events=", "hit", "hit"),
    ("integrity", STATE, "data", "data",
     "stage=preflight code=state_checkpoint reason=data unchanged=true current=false events=",
     "stage=preflight code=state_checkpoint reason=copy unchanged=true current=false events=", "miss", "hit"),
    ("propagation", DISPATCH, "failed", "propagation",
     "stage=complete code=ModFailed next_ok=true events=entry,failed",
     "stage=complete code=InvalidReply next_ok=true events=entry,failed", "hit", "miss"),
]


def digest(file):
    with file.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def build(report, phase):
    # Keep target files private to this job. Cargo never runs a test or selects the Host.
    binaries = {}
    commands = [
        ["build", "--manifest-path", "tests/mods/example-tool/Cargo.toml", "--lib",
         "--target-dir", os.environ["CM_TEST_MODS_TARGET_DIR"]],
        ["test", "--no-run", "-p", "cm-runtime", "--features", "fault-injection",
         "--lib", "--test", "runtime", "--test", "store"],
        ["test", "--no-run", "-p", "codex-modloader-abi", "--test", "c_layout"],
        ["test", "--no-run", "-p", "xtask", "--bin", "xtask"],
    ]
    for args in commands:
        cmd = ["cargo", *args, "--locked", "--message-format=json-render-diagnostics"]
        step = {"phase": phase, "package": "example-tool" if args[0] == "build" else args[3], "exit": None}
        report["builds"].append(step)
        output = subprocess.run(cmd, stdout=subprocess.PIPE, timeout=600)
        step["exit"] = output.returncode
        output.check_returncode()
        for line in output.stdout.splitlines():
            record = json.loads(line)
            if record.get("executable") and record["profile"]["test"]:
                name = record["target"]["name"]
                if name in binaries:
                    raise ValueError(f"ambiguous test binary {name}")
                binaries[name] = Path(record["executable"])
    if set(binaries) != {target for _, (target, _), *_ in CASES}:
        raise ValueError("missing or unexpected test binary")
    mod = Path(os.environ["CM_TEST_MODS_TARGET_DIR"]) / "debug/libexample_tool.so"
    report["programs"][phase] = {name: digest(path) for name, path in {**binaries, "example-tool": mod}.items()}
    return binaries


def run(binaries, test, role="pristine", case="", fault=""):
    target, name = test
    directory = {"xtask": "xtask", "c_layout": "crates/codex-modloader-abi"}.get(target, "crates/cm-runtime")
    env = {k: os.environ[k] for k in ("PATH", "RUSTUP_HOME", "CARGO_HOME", "HOME", "TMPDIR", "CM_TEST_MODS_TARGET_DIR")}
    if role != "pristine":
        env.update(FC_INPUT=case, FC_FAULT=fault)
    if role == "replacement":
        env["FC_REPLACEMENT"] = "1"
    if fault == "exit":
        env["FC_EXIT"] = "1"
    if fault == "zero":
        name += "_missing"
    row = {"target": target, "selector": name, "role": role, "fault": fault or None, "exit": None}
    try:
        proc = subprocess.run([binaries[target], "--exact", name, "--nocapture"], cwd=directory,
                              env=env, timeout=120, capture_output=True)
    except subprocess.TimeoutExpired:
        return dict(row, result="timeout")
    out = proc.stdout.decode(errors="replace")
    err = proc.stderr.decode(errors="replace")
    row.update(exit=proc.returncode, stdout_sha256=hashlib.sha256(proc.stdout).hexdigest(),
               stderr_sha256=hashlib.sha256(proc.stderr).hexdigest())
    processes = 2 if target in ("runtime", "store") else 1
    passed = out.count("test result: ok. 1 passed; 0 failed; 0 ignored;")
    failed = out.count("test result: FAILED. 0 passed; 1 failed; 0 ignored;")
    row.update(passed_processes=passed, failed_processes=failed)
    if proc.returncode == 0 and "running 0 tests" in out:
        return dict(row, result="zero")
    if (out.count("running 1 test\n") != processes or out.count("test result:") != processes
            or out.count(f"test {name} ...") != processes):
        return dict(row, result="selection_failure")
    success = proc.returncode == 0 and passed == processes and "panicked at " not in err
    if role == "pristine":
        return dict(row, result="pass" if success else "baseline_failed")
    sites = re.findall(r"^FC_AT ([\w/.-]+\.rs:\d+:)$", err, re.M)
    observations = re.findall(r"^FC_OBS (.+)$", err, re.M)
    done = err.splitlines().count("FC_DONE")
    failure = proc.returncode == 101 and failed == processes and err.count("panicked at ") == processes
    if failure and target == "c_layout" and not (observations or sites or done):
        if "FC_EXPECTED_C_FAILURE" in err and "FC_COMPILED" not in err:
            return dict(row, result="compile_failure")
        if "exit status: 37" in err and "FC_COMPILED" in err:
            return dict(row, result="unrelated_exit")
    if success and "FC_COMPILED" in err and not (observations or sites or done):
        return dict(row, result="early_return")
    if len(observations) != 1 or not sites:
        return dict(row, result="missing_assertion")
    events = re.findall(r"^FC_EVENT (.+)$", err, re.M)
    observation = observations[0] + " events=" + ",".join(events)
    # Only record known field values, including on an unexpected outcome.
    allowed = {pair for _, entry, sample, _, *values in CASES
               if entry == test and sample == case for value in values[:2] for pair in value.split()}
    row.update(observation=dict(pair.split("=", 1) for pair in observation.split() if pair in allowed),
               assertion=Path(sites[-1]).name)
    if not set(observation.split()) <= allowed:
        row["unexpected_observation_sha256"] = hashlib.sha256(observation.encode()).hexdigest()
    if success and done == 1:
        return dict(row, result="miss" if fault else "pass")
    if failure and not done and f"panicked at {sites[-1]}" in err:
        return dict(row, result="hit" if fault else "baseline_failed")
    return dict(row, result="unrelated_failure")


def compare(report):
    probes = runpy.run_path(str(SCRIPT.with_name("fault_coverage") / "probes.py"))
    for file in [ROOT, *ROOT.rglob("*")]:
        if file.is_symlink():
            raise ValueError("unexpected symlink in scratch source")
        file.chmod(file.stat().st_mode & ~0o222)
    pristine = build(report, "pristine")
    for test in dict.fromkeys([PLAN, *(row[1] for row in CASES)]):
        report["pristine"].append(run(pristine, test))
    if any(row["result"] != "pass" for row in report["pristine"]):
        raise ValueError("original test failed before mutation")
    probes["inject"]()
    os.environ["CARGO_NET_OFFLINE"] = "true"
    binaries = build(report, "instrumented")
    for fault, expected in [("compile", "compile_failure"), ("exit", "unrelated_exit"),
                            ("zero", "zero"), ("skip", "early_return")]:
        for role in ("original", "replacement"):
            control = run(binaries, ABI, role, "CellStyle", fault)
            report["controls"].append(dict(control, expected=expected, verified=control["result"] == expected))
    for family, test, case, fault, before, after, old, new in CASES:
        sample = {"family": family, "input": case, "fault": fault, "executions": [],
                  "supplemental_input": case == "abi-major"}
        report["cases"].append(sample)
        for mode, wanted in [("", before), (fault, after)]:
            for role, expected in [("original", old), ("replacement", new)]:
                expected = expected if mode else "pass"
                row = run(binaries, test, role, case, mode)
                observed = row.get("observation")
                ok = (row["result"] == expected and "unexpected_observation_sha256" not in row
                      and observed == dict(pair.split("=", 1) for pair in wanted.split()))
                sample["executions"].append(dict(row, expected=expected, verified=ok))
        sample["verified"] = all(row["verified"] for row in sample["executions"])
        sample["missed_by"] = [row["role"] for row in sample["executions"] if row["result"] == "miss"]
        print(f"{family}/{case}/{fault} verified={sample['verified']} missed_by={sample['missed_by']}", flush=True)
    report["verified"] = all(row["verified"] for row in report["controls"] + report["cases"])


def main():
    if (ROOT / ".git").exists() or SCRIPT.is_relative_to(ROOT) or ROOT != Path(os.environ["CARGO_TARGET_DIR"]).parent / "src":
        raise ValueError("expected isolated git archive")
    source = {key: os.environ["GITHUB_" + key.upper()]
              for key in ("repository", "sha", "workflow_sha", "run_id", "run_attempt", "job")}
    if source["workflow_sha"] != source["sha"] or platform.system() != "Linux" or platform.machine() != "x86_64":
        raise ValueError("unexpected workflow or runner")
    compiler = subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
    source.update(base=os.environ["FC_BASE"], host="linux-x64", execution=platform.machine(),
                  workflow=".github/workflows/m1-15-fault-coverage.yml", selection="libtest --exact --nocapture",
                  runtime_features=["fault-injection"], compiler=compiler[0],
                  target=next(line.removeprefix("host: ") for line in compiler if line.startswith("host: ")))
    if source["target"] != "x86_64-unknown-linux-gnu":
        raise ValueError("unexpected Rust host")
    report = {"schema": "cm/fault-coverage/1", "source": source, "verified": False,
              "builds": [], "programs": {}, "pristine": [], "controls": [], "cases": []}
    try:
        compare(report)
    finally:
        REPORT.write_text(json.dumps(report, indent=2) + "\n")
    if not report["verified"]:
        raise SystemExit("incomplete or unexpected fault comparison")


if __name__ == "__main__":
    main()
