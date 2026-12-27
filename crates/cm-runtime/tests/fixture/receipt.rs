// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 每次调用只接收一份断言结果。终端助手通过 Python 继承本次路径。
use cm_test_support::TempHome;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

pub const RECEIPT: &str = "CM_RUNTIME_TEST_RECEIPT";

// 临时目录名由本次调用生成，复制其他调用的回执也不能通过。
pub fn record(path: &Path, test: &str, result: Value) -> Value {
    let dir = path.parent().unwrap();
    let id = dir.file_name().unwrap().to_str().unwrap();
    json!([id, test, result])
}

pub fn finish(actual: Value) {
    let path = std::env::var_os(RECEIPT).expect("缺少本次断言回执路径");
    let path = Path::new(&path);
    let file = fs::File::create_new(path).unwrap();
    let thread = std::thread::current();
    let data = record(path, thread.name().unwrap(), actual);
    serde_json::to_writer(file, &data).unwrap();
}

pub fn verify(success: bool, path: &Path, expected: &Value) -> Result<(), &'static str> {
    if !success {
        return Err("子进程异常退出");
    }
    let actual: Value = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("缺少有效的断言回执")?;
    if &actual != expected {
        return Err("用例或断言结果不符");
    }
    Ok(())
}

pub fn run(command: &mut Command, test: &str, expected: Value) -> Output {
    let dir = TempHome::new().unwrap();
    let path = dir.path().join("receipt.json");
    let output = command.env(RECEIPT, &path).output().unwrap();
    let record = record(&path, test, expected);
    verify(output.status.success(), &path, &record)
        .unwrap_or_else(|reason| panic!("{test} {reason} {output:?}"));
    output
}
