"""以本地 ConPTY 捕获真实 CM 状态栏。只在 Windows 构建库执行。"""
import ctypes as ct
from ctypes import wintypes as w
import msvcrt
import os
import re
import subprocess
import sys
import threading
import time


class Startup(ct.Structure):
    _fields_ = [("cb", w.DWORD), ("names", w.LPWSTR * 3), ("layout", w.DWORD * 8),
                ("show", w.WORD), ("reserved", w.WORD), ("reserved_ptr", w.LPVOID),
                ("handles", w.HANDLE * 3), ("attributes", w.LPVOID)]


class Process(ct.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE),
                ("pid", w.DWORD), ("tid", w.DWORD)]


def check(binary, expected, args=("--no-daemon", "--no-alt-screen")):
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    kernel.InitializeProcThreadAttributeList.argtypes = (w.LPVOID, w.DWORD, w.DWORD, w.LPVOID)
    kernel.UpdateProcThreadAttribute.argtypes = (w.LPVOID, w.DWORD, ct.c_size_t, w.LPVOID,
                                                  ct.c_size_t, w.LPVOID, w.LPVOID)
    kernel.DeleteProcThreadAttributeList.argtypes = (w.LPVOID,)
    kernel.CloseHandle.argtypes = (w.HANDLE,)
    kernel.CreatePseudoConsole.argtypes = (w.DWORD, w.HANDLE, w.HANDLE, w.DWORD, w.LPVOID)
    kernel.CreateProcessW.argtypes = (w.LPCWSTR, w.LPWSTR, w.LPVOID, w.LPVOID, w.BOOL,
                                     w.DWORD, w.LPVOID, w.LPCWSTR, w.LPVOID, w.LPVOID)
    kernel.WaitForSingleObject.argtypes = (w.HANDLE, w.DWORD)
    src, keys = os.pipe()
    screen, dst = os.pipe()
    console = w.HANDLE()
    capture = bytearray()
    seen = threading.Event()
    child = Process()
    startup = Startup()
    startup.cb = ct.sizeof(startup)
    startup.layout[7] = 0x100  # STARTF_USESTDHANDLES，三个标准句柄由 ConPTY 建立。
    size = ct.c_size_t()
    kernel.InitializeProcThreadAttributeList(None, 1, 0, ct.byref(size))
    attributes = ct.create_string_buffer(size.value)
    if not kernel.InitializeProcThreadAttributeList(attributes, 1, 0, ct.byref(size)):
        raise ct.WinError(ct.get_last_error())
    startup.attributes = ct.addressof(attributes)

    def display():
        plain = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", bytes(capture))
        return b"".join(plain.split()).decode(errors="replace")

    def drain():
        try:
            while block := os.read(screen, 16384):
                capture.extend(block)
                if b"\x1b[6n" in block:
                    os.write(keys, b"\x1b[1;1R")
                if expected in display():
                    seen.set()
        except OSError:
            return

    reader = threading.Thread(target=drain, daemon=True)
    try:
        result = kernel.CreatePseudoConsole(164 | (48 << 16), msvcrt.get_osfhandle(src),
                                            msvcrt.get_osfhandle(dst), 0, ct.byref(console))
        if result:
            raise OSError(f"CreatePseudoConsole {result:#x}")
        reader.start()
        if not kernel.UpdateProcThreadAttribute(attributes, 0, 0x00020016, console,
                                                ct.sizeof(console), None, None):
            raise ct.WinError(ct.get_last_error())
        command = ct.create_unicode_buffer(subprocess.list2cmdline(
            [binary, *args]))
        if not kernel.CreateProcessW(binary, command, None, None, False, 0x80000, None,
                                     None, ct.byref(startup), ct.byref(child)):
            raise ct.WinError(ct.get_last_error())
        deadline = time.monotonic() + 45
        pending = expected == "Targetlanguage"
        while not seen.wait(.1):
            if pending and "OpenAICodex" in display():
                pending = False
                time.sleep(1)
                for byte in b"/cm config":
                    os.write(keys, bytes([byte]))
                    time.sleep(.05)
                time.sleep(.35)
                os.write(keys, b"\r")
            if kernel.WaitForSingleObject(child.process, 0) == 0 and seen.wait(1):
                break
            if time.monotonic() > deadline or kernel.WaitForSingleObject(child.process, 0) == 0:
                raise AssertionError(f"未看到 {expected!r}，最后一屏 {display()[-1400:]}")
    finally:
        kernel.DeleteProcThreadAttributeList(attributes)
        os.close(src)
        os.close(dst)
        if child.process:
            os.write(keys, b"\x03\x03")
            kernel.WaitForSingleObject(child.process, 2000)
        if console:
            kernel.ClosePseudoConsole(console)
        if child.process:
            kernel.WaitForSingleObject(child.process, 5000)
            kernel.CloseHandle(child.thread)
            kernel.CloseHandle(child.process)
        if reader.is_alive():
            reader.join(2)
        os.close(keys)
        os.close(screen)


if __name__ == "__main__":
    check(sys.argv[1], sys.argv[2], [*sys.argv[3:], "--no-daemon", "--no-alt-screen"])
