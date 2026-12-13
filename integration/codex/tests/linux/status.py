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
            # 终端后端可用基本色或调色板表示红底。颜色索引 1 本身不表示粗体。
            red = any(re.search(rb"(?:^|;)(?:41|48;5;1)(?:;|$)", style) for style in styles)
            bold = any(b"1" in re.sub(rb"(?:38|48);5;[0-9]+", b"", style).split(b";")
                       for style in styles)
            assert red and bold, styles

    check_tui(binary, cwd, env, scenario=inspect)
