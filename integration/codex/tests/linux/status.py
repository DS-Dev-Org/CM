"""通过真实终端断言状态栏，危险模式还要有背景色和粗体。"""
import re

from extensions import check_tui


def check(binary, cwd, env, expected, unrestricted):
    def inspect(_master, pump, _display, buf):
        pump(12, expected)
        if unrestricted:
            screen = bytes(buf)
            pos = screen.rfind(b"danger-full-access")
            assert pos != -1, "未显示完整的无沙箱状态"
            styles = re.findall(rb"\x1b\[([0-9;]+)m", screen[:pos][-160:])
            codes = [v for style in styles for v in style.split(b";")]
            assert b"1" in codes and b"41" in codes, styles

    check_tui(binary, cwd, env, scenario=inspect)
