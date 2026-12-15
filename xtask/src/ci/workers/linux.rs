// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 两种协议都先在 manylinux 生成输入，只有 Linux 的冒烟和后续打包使用原生 runner。
use super::Platform;

pub(super) fn jobs(template: &str, platform: &Platform, test: bool) -> String {
    let (build, rest) = template.split_once("@POST_TEST@\n").unwrap();
    let (local, rest) = rest.split_once("@CACHE_REPORT@\n").unwrap();
    let (report, rest) = rest.split_once("@REPORT_UPLOAD@\n").unwrap();
    let (upload, package) = rest.split_once("@END_REPORT@\n").unwrap_or((rest, ""));
    if platform.image.is_none() {
        return format!("{build}{local}{report}{upload}{package}")
            .replace("@LINUX_OUTPUT@\n", "")
            .replace("@LINUX_PHASE@\n", "");
    }
    let build = build
        .replace(
            "@LINUX_OUTPUT@",
            "    outputs:\n      bundle: ${{ steps.handoff.outputs.artifact-id }}",
        )
        .replace("@LINUX_PHASE@", "      CM_LINUX_PHASE: prepare");
    let transfer = include_str!("../linux/transfer.yml")
        .replace("@WHEN@", if test { "smoke" } else { "package" });
    // 短计划和编译失败仍然在原作业里出报告。有交接时只允许原生作业发布最终报告。
    let fallback = upload.replace(
        "steps.checkout.outcome == 'success'",
        "steps.checkout.outcome == 'success' && steps.handoff.outcome != 'success'",
    );
    let native = include_str!("../linux/native.yml")
        .replace("@PARENT@", if test { "verify" } else { "build" })
        .replace("@REVISION@", if test { "source.sha" } else { "sha" });
    let result = upload.replace("steps.checkout.outcome", "steps.restore.outcome");
    format!("{build}{report}{transfer}{fallback}\n{native}{result}{package}")
}

#[cfg(test)]
mod tests {
    use crate::ci::PLATFORMS;
    use crate::ci::plan::candidate::REPOSITORY;
    use crate::ci::workers::{Kind, render, render_test};

    #[test]
    fn only_linux_hands_smoke_to_the_same_architecture() {
        for p in PLATFORMS {
            for kind in [Kind::Standard, Kind::Mbx] {
                for (test, workflow) in [
                    (true, render_test(REPOSITORY, p, kind).unwrap()),
                    (false, render(REPOSITORY, p, kind).unwrap()),
                ] {
                    if p.image.is_none() {
                        assert!(!workflow.contains("native-smoke:"));
                        assert!(!workflow.contains("CM_LINUX_PHASE"));
                        continue;
                    }
                    let (original, shared) = if !test
                        && let Some((original, shared)) = workflow.split_once("\n  verify:\n")
                    {
                        (original, Some(shared))
                    } else {
                        (workflow.as_str(), None)
                    };
                    if super::super::shared_entry(REPOSITORY, p, kind) && !test {
                        let (verify, rest) = shared
                            .expect("缺少普通推送验收")
                            .split_once("\n  verify-native:\n")
                            .unwrap();
                        let (native, delivery) = rest.split_once("\n  delivery:\n").unwrap();
                        assert!(verify.contains(&format!("container: {}", p.image.unwrap())));
                        assert!(!verify.contains(" --stage smoke "));
                        assert!(verify.contains("steps.handoff.outputs.artifact-id"));
                        assert!(native.contains("needs: verify"));
                        assert!(native.contains(&format!("runs-on: {}", p.runner)));
                        assert!(!native.contains("container:"));
                        assert!(!native.contains("GH_TOKEN"));
                        assert!(native.contains("digest-mismatch: error"));
                        assert_eq!(native.matches(" --stage smoke ").count(), 1);
                        assert!(!delivery.contains(" --stage smoke "));
                        assert!(!delivery.contains("cargo xtask"));
                    }
                    let (build, native) = original.split_once("\n  native-smoke:\n").unwrap();
                    assert!(build.contains(&format!("container: {}", p.image.unwrap())));
                    assert!(build.contains(" --stage test "));
                    assert!(!build.contains(" --stage smoke "));
                    assert!(!build.contains(" --stage package "));
                    assert!(build.contains("steps.handoff.outputs.artifact-id"));
                    assert!(native.contains(&format!("runs-on: {}", p.runner)));
                    assert!(!native.contains("container:"));
                    assert!(!native.contains("GH_TOKEN"));
                    assert!(native.contains("digest-mismatch: error"));
                    assert!(native.contains(if test {
                        "needs: verify"
                    } else {
                        "needs: build"
                    }));
                    assert_eq!(native.matches(" --stage smoke ").count(), 1);
                    assert!(native.find(" --stage smoke ") < native.find(" --stage package "));
                    assert_eq!(
                        native.contains("ci-output/*.tar.gz"),
                        !test && kind == Kind::Standard
                    );
                }
            }
        }
    }
}
