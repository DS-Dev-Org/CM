"""作业内一次采集。只输出经过筛选的标量、文件摘要及探测来源。"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import time

FORMAT = 1
VERSION = r"\d+(?:\.\d+){1,4}"
ARCH = {"AMD64": "x86_64", "ARM64": "aarch64", "arm64": "aarch64", "x86_64": "x86_64",
        "aarch64": "aarch64", "X64": "x86_64"}


def command(*args):
    try:
        p = subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           timeout=12, check=False, encoding="utf-8", errors="replace")
        # 链接器同时打印版本与无输入错误时，只从受限命令的输出中解析明确的版本字段。
        if (p.returncode and Path(args[0]).name.lower() not in ("cl.exe", "link.exe")
                and args != ("xcrun", "ld", "-v")):
            return ""
        return p.stdout.strip()[:1048576 if args[0] == "ldconfig" else 4096]
    except (OSError, subprocess.TimeoutExpired):
        return ""


def match(text, pattern=VERSION):
    result = re.search(pattern, text)
    return result.group(result.lastindex or 0) if result else None


def value(observed, source, reason="unavailable"):
    return {"value": observed or None, "via": source, "unknown": None if observed else reason}


def file_digest(path):
    if not path:
        return None
    try:
        with open(path, "rb") as f:
            return hashlib.file_digest(f, "sha256").hexdigest()
    except OSError:
        return None


def file_tool(path, source):
    return value(file_digest(path), source, "file-unreadable")


def windows_kits():
    try:
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows Kits\Installed Roots",
                            0, winreg.KEY_READ | winreg.KEY_WOW64_32KEY) as handle:
            return Path(winreg.QueryValueEx(handle, "KitsRoot10")[0])
    except (ImportError, OSError):
        return None


def windows_sdk(arch, env, root):
    """只查版本目录和实际选用的头文件与目标库，不遍历 SDK。"""
    version = env.get("WindowsSDKVersion", "").strip("\\/")
    if not root:
        return value(None, "Windows Kits")
    try:
        choices = [version] if version else sorted(
            (p.name for p in (root / "Include").iterdir() if re.fullmatch(VERSION, p.name)),
            key=lambda s: tuple(map(int, s.split("."))), reverse=True)
        for v in choices:
            if re.fullmatch(VERSION, v) and (root / "Include" / v / "um/windows.h").is_file() and (
                    root / "Lib" / v / "um" / arch / "kernel32.lib").is_file():
                return value(v, "WindowsSDKVersion+files" if version else "Windows Kits+target library")
    except OSError:
        pass
    return value(None, "Windows Kits", "missing-target-sdk")


def compiler_path(target, env, run, which):
    compiler = which("cl.exe")
    if not compiler:
        install = env.get("VCToolsInstallDir")
        if not install:
            where = Path(env.get("ProgramFiles(x86)", r"C:\Program Files (x86)")) / \
                "Microsoft Visual Studio/Installer/vswhere.exe"
            base = run(str(where), "-latest", "-products", "*", "-property", "installationPath")
            if base:
                vs = Path(base) / "VC"
                try:
                    tools = (vs / "Auxiliary/Build/Microsoft.VCToolsVersion.default.txt").read_text().strip()
                    if re.fullmatch(VERSION, tools):
                        install = vs / "Tools/MSVC" / tools
                except OSError:
                    pass
        if install:
            for host in (f"Host{target}", "Hostx64"):
                cl = Path(install) / "bin" / host / target / "cl.exe"
                if cl.is_file():
                    compiler = str(cl)
                    break
    return compiler


def windows(arch, env, run, which):
    target = {"x86_64": "x64", "aarch64": "arm64"}[arch]
    root = Path(env["WindowsSdkDir"]) if env.get("WindowsSdkDir") else windows_kits()
    compiler = compiler_path(target, env, run, which)
    linker = str(Path(compiler).with_name("link.exe")) if compiler else which("link.exe")
    desc = run(compiler, "/Bv") if compiler else ""
    detected = match(desc.lower(), r"\b(x64|arm64|x86)\b")
    result = {"msvc": value(match(desc) if detected == target else None, "cl /Bv", "compiler-target"),
              "msvc_target": value(detected, "cl /Bv"),
              "linker": value(match(run(linker, "/?")) if linker else None, "link /?"),
              "windows_sdk": windows_sdk(target, env, root)}
    for dll in RUNTIMES["windows"]:
        result[dll] = file_tool(Path(env.get("SystemRoot", r"C:\Windows")) / "System32" / dll, "System32")
    return result


def linux(run, which):
    libs = run("ldconfig", "-p")
    result = {"glibc": value(match(run("getconf", "GNU_LIBC_VERSION")), "getconf"),
              "cc": value(match(run("cc", "-dumpfullversion")), "cc -dumpfullversion"),
              "linker": value(match(run("ld", "--version")), "ld --version"),
              "bwrap": file_tool(which("bwrap"), "PATH")}
    for lib in RUNTIMES["linux"]:
        path = match(libs, r"(?m)^\s*" + re.escape(lib) + r"\s+.*?=>\s+(/\S+)")
        result[lib] = file_tool(path, "ldconfig+file")
    return result


def apple_linker(run):
    version = match(run("xcrun", "ld", "-v"), r"(?:ld64-|ld-|ld version )(" + VERSION + ")")
    if version:
        return value(version, "xcrun ld -v")
    try:
        details = json.loads(run("xcrun", "ld", "-version_details"))
    except ValueError:
        details = None
    if isinstance(details, dict):
        version = details.get("version")
        if isinstance(version, str) and re.fullmatch(VERSION, version):
            return value(version, "xcrun ld -version_details")
    # 两种版本格式均不可用时，精确绑定所选链接器的字节。文件摘要不适用版本例外。
    selected = run("xcrun", "--find", "ld")
    hashed = file_digest(selected) if selected and Path(selected).is_absolute() else None
    return value("sha256:" + hashed if hashed else None, "xcrun --find ld+file", "linker-unconfirmed")


def apple(target, env, run):
    deployment = env.get("MACOSX_DEPLOYMENT_TARGET")
    if not deployment:
        deployment = match(run("rustc", "--print", "deployment-target", "--target", target),
                           r"MACOSX_DEPLOYMENT_TARGET=(" + VERSION + ")")
    selected = env.get("SDKROOT") or "macosx"
    return {"xcode": value(match(run("xcodebuild", "-version"), r"Xcode (" + VERSION + ")"), "xcodebuild"),
            "clang": value(match(run("xcrun", "clang", "--version"), r"clang version (" + VERSION + ")"), "xcrun"),
            "linker": apple_linker(run),
            "apple_sdk": value(match(run("xcrun", "--sdk", selected, "--show-sdk-version")), "xcrun --sdk"),
            "deployment": value(deployment if deployment and re.fullmatch(VERSION, deployment) else None,
                                "MACOSX_DEPLOYMENT_TARGET" if env.get("MACOSX_DEPLOYMENT_TARGET") else "rustc")}


def identity(name, pipeline, env, native):
    host, target = env["host"], env["target"]
    series = name.split("-")[0]
    rosetta = (series, host, target) == ("macos", "aarch64-apple-darwin", "x86_64-apple-darwin")
    return dict(platform=name, pipeline=pipeline, runner=env["runner"], system=series,
                host=host, target=target, host_arch=host.split("-")[0], arch=target.split("-")[0],
                build="cross" if host != target else "native", execution="rosetta2" if rosetta else "native",
                stage="native-smoke" if native else "worker",
                container=None if native else (env["container"] or "").split("@")[0] or None)


def python_series(version):
    """只识别正式的 X.Y.Z。完整版本仍保留在快照和执行指纹里。"""
    if not isinstance(version, str):
        return None
    component = r"(?:0|[1-9][0-9]*)"
    match = re.fullmatch(rf"({component}\.{component})\.{component}", version)
    return match[1] if match else None


def dependencies(snapshot, phase, libraries=()):
    """每个调用方只取得本阶段的依赖，缺少必要字段时保留未知。"""
    system = snapshot["identity"]["system"]
    keys = set(libraries)
    if phase == "compile":
        keys.update({"linux": ("cc", "linker", "glibc"),
                     "windows": ("msvc", "msvc_target", "linker", "windows_sdk"),
                     "macos": ("xcode", "clang", "linker", "apple_sdk", "deployment")}[system])
    elif phase != "rust":
        keys.add("python")
        if phase == "extensions" and system == "linux":
            keys.add("bwrap")
    if system == "linux":
        keys.add("glibc")
    values = {k: snapshot["tools"].get(k, {}).get("value") for k in sorted(keys)}
    # 完全命中时没有新 runner 供复核，旧记录也必须有可确认的正式版本。
    if "python" in values and not python_series(values["python"]):
        values["python"] = None
    return values


def execution_inputs(record, phase, consumed=()):
    """保留完整原始记录。仅在派生的执行输入中剔除未被测试读取的审计字段。"""
    audit = {"ImageVersion", "ImageOS", "ImageRelease", "release", "container_digest"}
    if phase == "rust":
        audit.add("python")
    ignored = audit - set(consumed)
    return dict(record, environment={k: v for k, v in record["environment"].items() if k not in ignored})


def differences(source, target, phase, libraries=()):
    """固定条件必须相等。工具差异留给可信规则核对，两端未知也算缺项。"""
    result = {}
    for field in sorted(source["identity"].keys() | target["identity"].keys()):
        a, b = (s["identity"].get(field) for s in (source, target))
        if a != b or (field != "container" and not a):
            result["identity." + field] = {"from": a, "to": b, "reason": "platform"}
    left, right = (dependencies(s, phase, libraries) for s in (source, target))
    for key in sorted(left.keys() | right.keys()):
        a, b = left.get(key), right.get(key)
        if not a or not b or a != b:
            reason = "different" if a and b else "unknown"
            result[key] = {"from": a, "to": b, "reason": reason}
    return result


def collect(name, pipeline, env, native=False, variables=None, run=command, which=shutil.which):
    """env 为计划中的平台声明。只按白名单读取 runner 变量。"""
    start = time.perf_counter_ns()
    variables = os.environ if variables is None else variables
    fixed = identity(name, pipeline, env, native)
    arch = fixed["arch"]
    system = fixed["system"]
    observed = ARCH.get(platform.machine())
    actual_os = {"Windows": "windows", "Linux": "linux", "Darwin": "macos"}.get(platform.system())
    if observed != fixed["host_arch"] or actual_os != system:
        raise ValueError("作业系统或宿主架构与计划不符")
    if variables.get("RUNNER_ARCH") and ARCH.get(variables["RUNNER_ARCH"]) != observed:
        raise ValueError("runner 架构与宿主不符")
    audit = {k: v for k in ("ImageOS", "ImageVersion", "ImageRelease", "RUNNER_OS", "RUNNER_ARCH")
             if (v := variables.get(k)) and re.fullmatch(r"[A-Za-z0-9._ -]{1,72}", v)}
    audit["release"] = platform.release()[:96]
    if fixed["container"]:
        audit["container_digest"] = match(env["container"], r"sha256:[0-9a-f]{64}") or match(
            variables.get("CM_CONTAINER_DIGEST", ""), r"^sha256:[0-9a-f]{64}$")
        if variables.get("CM_CONTAINER_DIGEST") == audit["container_digest"] and audit["container_digest"]:
            audit["CM_CONTAINER_DIGEST"] = audit["container_digest"]
    if system == "windows":
        tools = windows(arch, variables, run, which)
        fixed["series"] = platform.release()
    elif system == "linux":
        tools = linux(run, which)
        release = platform.freedesktop_os_release()
        fixed["series"] = release.get("ID", "") + "-" + release.get("VERSION_ID", "").split(".")[0]
    else:
        tools = apple(fixed["target"], variables, run)
        fixed["series"] = match(run("sw_vers", "-productVersion"), r"^\d+")
    tools["python"] = value(platform.python_version(), "python runtime")
    return {"format": FORMAT, "identity": fixed, "tools": tools, "audit": audit,
            "metrics": {"collections": 1, "elapsed_us": max(1, (time.perf_counter_ns() - start) // 1000)}}


RUNTIMES = {
    "windows": ("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "ucrtbase.dll"),
    "linux": ("libgcc_s.so.1", "libstdc++.so.6", "libz.so.1", "libasound.so.2", "libcap.so.2"),
}


def linked(system, output):
    """只解析目标文件的导入清单，不启动程序或运行 ldd。"""
    if system == "windows":
        names = set(re.findall(r"(?im)^\s*([\w.-]+\.dll)\s*$", output.lower()))
        if any(n.startswith("api-ms-win-crt-") for n in names):
            names.add("ucrtbase.dll")
    elif system == "linux":
        names = set(re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", output))
    else:
        # Mach-O 的安装名和兼容版本由文件摘要绑定，系统库使用目标与部署版本边界。
        return [] if "(compatibility version " in output else None
    return sorted(names.intersection(RUNTIMES[system])) if names else None


def libraries(identity):
    """每个文件只读一次导入表，系统工具及库摘要仍取自本作业的单次快照。"""
    system = identity["system"]
    if system == "windows":
        cl = compiler_path("x64" if identity["arch"] == "x86_64" else "arm64", os.environ,
                           command, shutil.which)
        args = [str(Path(cl).with_name("link.exe")), "/dump", "/dependents", "/nologo"] if cl else []
    elif system == "linux":
        args = ["readelf", "-d"]
    else:
        args = ["xcrun", "otool", "-L"]
    programs = json.loads(Path("target/ci-programs.json").read_bytes())
    result = {}
    for key, program in programs.items():
        path = Path(program["file"]).resolve(strict=True)
        if not path.is_relative_to(Path.cwd().resolve()):
            raise ValueError("程序文件越界")
        result[key] = linked(system, command(*args, str(path))) if args else None
    return result


if __name__ == "__main__":
    if sys.argv[1] == "--libraries":
        print(json.dumps(libraries(json.loads(sys.argv[2])), sort_keys=True))
    else:
        print(json.dumps(collect(*json.loads(sys.argv[1])), sort_keys=True))
