"""配对仅用于性能观察，不修改功能结论，也不为采样重跑任何用例。"""
from fractions import Fraction
from math import isfinite
from statistics import median

KEYS = ("entry","platform","pipeline","scenario","mode","selection","resources","cache","experiment")
PROOFS = ("source","baseline","toolchain","assertions","case_inventory","artifacts","result")
MODES = {"auto","retest","rebuild","clean","cold"}
SCENARIOS = {"cold","warm","partial","restored","reused"}


def target(entry, platform):
    if entry == "quick":
        return {"windows-x64":35, "linux-x64":20}[platform]
    if entry == "worker":
        return 50 if platform == "macos-x64" else 20
    raise ValueError("未知入口")


def regression(growth, confirmed):
    if growth <= 5:
        return "record"
    if growth <= 10:
        return "warn"
    if growth <= 20:
        return "investigate"
    return "block-rollout" if confirmed else "repeat-pair"


def eligible(left, right):
    reasons = []
    for side in (left, right):
        if side.get("status") != "success":
            reasons.append(side.get("status") or "unknown")
        if side.get("issues"):
            reasons.append("incomplete")
        if side.get("mode") not in MODES or side.get("scenario") not in SCENARIOS:
            reasons.append("unknown-mode")
        if not side.get("executed") or side.get("scenario") == "reused":
            reasons.append("no-execution")
        if not side.get("origin"):
            reasons.append("missing-origin")
        for field in ("rust","wall","runner","queue"):
            v = side.get(field)
            if type(v) not in (int,float) or not isfinite(v) or v < 0 or (field!="queue" and not v):
                reasons.append("missing-" + field)
    for key in KEYS + PROOFS:
        if not left.get(key) or left.get(key) != right.get(key):
            reasons.append("mismatch-" + key)
    return sorted(set(reasons))


def distribution(values):
    return dict(median=median(values), slowest=max(values), minimum=min(values),
                range=max(values)-min(values))


def compare(pairs, *, confirmed=False):
    """一个平台、入口、流水线与场景单独判定。计算前保留原始值，展示时才舍入。"""
    if not pairs:
        raise ValueError("缺少对照范围")
    first = pairs[0][0]
    cohort = {k:first[k] for k in KEYS}
    goal = target(cohort["entry"], cohort["platform"])
    evidence, rates, accepted, seen = [], [], [], set()
    for left, right in pairs:
        reasons = eligible(left, right)
        if any(left.get(k) != v for k,v in cohort.items()):
            reasons.append("different-cohort")
        keys = [side.get("origin") for side in (left,right)]
        if keys[0] == keys[1] or any(k in seen for k in keys):
            reasons.append("duplicate-origin")
        row = dict(baseline=left, candidate=right, excluded=reasons)
        if not reasons:
            seen.update(keys)
            before, after = (Fraction(str(s["rust"])) for s in (left,right))
            rate = (before-after)*100/before
            rates.append(rate)
            accepted.append((left,right))
            row.update(reduction=float(rate), wall_delta=right["wall"]-left["wall"],
                       excluding_queue_delta=(right["wall"]-right["queue"])-(left["wall"]-left["queue"]))
        evidence.append(row)
    value = dict(cohort=cohort, target=goal, pairs=evidence, count=len(rates),
                 performance="insufficient", regression="insufficient", cost="insufficient")
    if not accepted:
        return value
    change = median(rates)
    cpu = [sum(Fraction(str(p[i]["runner"])) for p in accepted) for i in (0,1)]
    growth = (cpu[1]-cpu[0])*100/cpu[0]
    value.update(median_reduction=float(change), runner_growth=float(growth),
                 distribution={k:[distribution([p[i][k] for p in accepted]) for i in (0,1)]
                               for k in ("rust","wall","runner","queue")})
    if len(rates) >= 5:
        value.update(performance="met" if change >= goal else "missed",
                     regression=regression(-change, confirmed), cost="review" if growth > 50 else "record")
    return value
