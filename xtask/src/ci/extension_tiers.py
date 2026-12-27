"""把原 extensions 的独立入口与多 mod 组合逐项核对，保留原套件。"""
import os
from pathlib import Path
import tempfile

import smoke

CASES = ("management", "lifecycle", "security", "statusbar", "cli-extension", "search", "tui", "multi-mod")


def expand(names, posix):
    result = []
    for name in names:
        if name == "extensions":
            result.extend(k for k in CASES if posix or k != "tui")
        elif name not in CASES or (name == "tui" and not posix):
            raise ValueError(f"不可用的扩展入口 {name}")
        else:
            result.append(name)
    if not result:
        raise ValueError("缺少扩展入口")
    return list(dict.fromkeys(result))


def run(case, binary, fixtures):
    from extensions import check_banners, check_cli, check_combination, check_search, model_server, setup
    from lifecycle import check_lifecycle
    from management import check_management
    from security_checks import check_security
    from statusbar import check_statusbar

    expand([case], os.name == "posix")
    simple = {"management": check_management, "lifecycle": check_lifecycle,
              "security": check_security, "statusbar": check_statusbar}
    if case in simple:
        return simple[case](binary, fixtures)
    with tempfile.TemporaryDirectory(prefix="cm-extensions-") as directory, model_server() as (url, requests):
        root = Path(directory).resolve()
        _, cm, env, command = setup(binary, fixtures, root, url)
        if case == "cli-extension":
            check_cli(command)
        elif case == "tui":
            check_banners(binary, root, cm, env)
        elif case in ("multi-mod", "search"):
            # 搜索请求依赖同一轮真实 greet 的前两条请求。
            check_combination(command, requests)
            if case == "search":
                check_search(cm, command, requests)
        else:
            raise ValueError(case)


def inputs(case, common, tests=smoke.TESTS):
    # 保留未分类输入。只排除已确认独立的断言和其他入口。
    omit = {"verify_extensions"}
    if case != "cli-extension":
        omit.add("check_cli")
    if case != "tui":
        omit.add("check_banners")
    if case != "search":
        omit.add("check_search")
    if case not in ("search", "multi-mod"):
        omit.update(("check_combination", "check_turn"))
    if case in ("cli-extension", "search", "multi-mod"):
        omit.add("check_tui")
    code = {"extensions": smoke.code_hash(tests / "extensions.py", omit),
            "tiers": smoke.file_hash(Path(__file__)), "model": smoke.file_hash(tests / "model_io.py")}
    shared = dict(common["shared"])
    for file, owner in (("management", "management"), ("statusbar", "statusbar"),
                        ("lifecycle", "lifecycle"), ("security_checks", "security")):
        shared.pop(file + ".py")
        path = tests / (file + ".py")
        if owner == case:
            code[file] = smoke.file_hash(path)
        elif case == "management" and file == "lifecycle":
            code[file] = smoke.code_hash(path, {"check_lifecycle", "hot_reload", "restart"})
        elif case in ("management", "lifecycle") and file == "security_checks":
            code[file] = smoke.code_hash(path, {"check_security", "check_git_status", "sandbox", "status"})
    return dict(common, domain="cm/extensions/1", case=case, code=code, shared=shared)
