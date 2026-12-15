"""只为读取操作做有限重试。写请求和身份校验都不能通过重试改写结果。"""

import re
import subprocess
import sys
import time


def status(error):
    match = re.search(rb"\bHTTP (\d{3})\b", error.stderr or b"")
    if match:
        return int(match[1])
    return None


def read(path, call):
    delays = (2, 5, 10, 20)
    for attempt in range(len(delays) + 1):
        try:
            return call()
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            code = status(error)
            # 刚返回编号的运行可能还不可见。工件不存在的降级由来源校验器决定。
            recent = code == 404 and re.search(r"/actions/runs/[1-9]\d*$", path)
            network = isinstance(error, subprocess.TimeoutExpired) or (
                code is None and re.search(
                    rb"(?:connection reset by peer|TLS handshake timeout|i/o timeout|unexpected EOF)",
                    error.stderr or b"", re.I
                )
            )
            retry = network or recent or code in (408, 429, 500, 502, 503, 504)
            # 只输出状态和次数。响应内容可能带有凭据或候选文本。
            print(f"GitHub GET HTTP={code or 'unknown'} attempt={attempt + 1}", file=sys.stderr)
            if not retry or attempt == len(delays):
                raise
            time.sleep(delays[attempt])
