#!/usr/bin/env python3
"""Generate crates/calendar/tests/fixtures/recurrence_dateutil.json.

Expected recurrence instances come from python-dateutil, an independent,
long-established implementation. The Rust test
(crates/calendar/tests/recurrence_conformance.rs) checks our wrapper around
the `occur` crate against them, so any `occur` upgrade or fork is verified.

Inputs: tools/recurrence_curated_cases.json (hand-picked edge cases) plus
deterministic random rules shaped like real-world ones.

    python3 -m pip install python-dateutil   # tested with 4.0.0
    python3 tools/gen_recurrence_fixtures.py
"""
import json, pathlib, random, signal
from datetime import datetime, timezone
from zoneinfo import ZoneInfo
import dateutil
from dateutil.rrule import rrulestr

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "crates/calendar/tests/fixtures/recurrence_dateutil.json"
N_RANDOM, LIMIT, SEED = 400, 30, 20261228
ZONES = ["UTC", "America/New_York", "America/Los_Angeles", "Europe/London", "Europe/Berlin",
         "Australia/Sydney", "Australia/Lord_Howe", "Asia/Kolkata", "Asia/Tokyo", "America/Sao_Paulo",
         "Pacific/Chatham", "America/St_Johns"]
DAYS = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"]

def random_case(r: random.Random, i: int) -> dict:
    freq = r.choices(["DAILY", "WEEKLY", "MONTHLY", "YEARLY", "HOURLY", "MINUTELY"], [25, 30, 25, 12, 5, 3])[0]
    parts = [f"FREQ={freq}"]
    if r.random() < 0.3: parts.append(f"INTERVAL={r.randint(2, 4)}")
    if freq in ("WEEKLY", "DAILY") and r.random() < 0.6:
        parts.append("BYDAY=" + ",".join(sorted(r.sample(DAYS, r.randint(1, 4)), key=DAYS.index)))
    if freq == "MONTHLY":
        c = r.random()
        if c < 0.35: parts.append("BYMONTHDAY=" + ",".join(str(r.choice([1, 2, 10, 15, 28, 29, 30, 31, -1, -2])) for _ in range(r.randint(1, 2))))
        elif c < 0.7: parts.append("BYDAY=" + f"{r.choice([1, 2, 3, 4, -1, -2])}{r.choice(DAYS)}")
        elif c < 0.9:
            parts.append("BYDAY=" + ",".join(r.sample(DAYS[:5], r.randint(2, 5))))
            parts.append(f"BYSETPOS={r.choice([1, 2, -1, -2])}")
    if freq == "YEARLY":
        c = r.random()
        if c < 0.4: parts.append(f"BYMONTH={r.randint(1, 12)}"); parts.append(f"BYMONTHDAY={r.choice([1, 14, 29, 31, -1])}")
        elif c < 0.7: parts.append(f"BYMONTH={r.randint(1, 12)}"); parts.append(f"BYDAY={r.choice([1, 2, -1])}{r.choice(DAYS)}")
        elif c < 0.8: parts.append(f"BYWEEKNO={r.choice([1, 10, 52, 53])}"); parts.append(f"BYDAY={r.choice(DAYS)}")
    if freq in ("HOURLY", "MINUTELY") and r.random() < 0.5:
        parts.append("BYDAY=" + ",".join(sorted(r.sample(DAYS[:5], r.randint(1, 5)), key=DAYS.index)))
    if freq == "DAILY" and r.random() < 0.2:
        parts.append("BYHOUR=" + ",".join(map(str, sorted(r.sample(range(0, 24), r.randint(1, 3))))))
    if r.random() < 0.2: parts.append(f"WKST={r.choice(DAYS)}")
    year = r.randint(2024, 2030)
    if r.random() < 0.5: parts.append(f"COUNT={r.randint(1, LIMIT)}")
    elif r.random() < 0.7: parts.append(f"UNTIL={year + r.randint(0, 3)}{r.randint(1, 12):02d}15T120000Z")
    start = f"{year}-{r.randint(1, 12):02d}-{r.randint(1, 28):02d}T{r.choice([0, 1, 2, 8, 9, 12, 17, 23]):02d}:{r.choice([0, 15, 30]):02d}:00"
    return {"name": f"random-{i:03d}", "tz": r.choice(ZONES), "start": start, "rule": ";".join(parts)}

class Timeout(Exception): pass
def on_alarm(*_): raise Timeout()

def expand(case: dict):
    tz = ZoneInfo(case["tz"])
    start = datetime.fromisoformat(case["start"]).replace(tzinfo=tz)
    signal.signal(signal.SIGALRM, on_alarm); signal.alarm(5)
    try:
        out = []
        for d in rrulestr(case["rule"], dtstart=start):
            out.append(d.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"))
            if len(out) >= LIMIT: break
        return out
    finally:
        signal.alarm(0)

def main():
    cases = json.loads((ROOT / "tools/recurrence_curated_cases.json").read_text())
    r = random.Random(SEED)
    cases += [random_case(r, i) for i in range(N_RANDOM)]
    fixtures, skipped = [], 0
    for c in cases:
        try:
            c["expected_utc"] = expand(c)
            fixtures.append(c)
        except (Timeout, ValueError):
            skipped += 1
    OUT.write_text(json.dumps({"generator": "python-dateutil " + dateutil.__version__, "limit": LIMIT, "cases": fixtures}, indent=1) + "\n")
    print(f"{len(fixtures)} fixtures written to {OUT.relative_to(ROOT)} ({skipped} skipped)")

if __name__ == "__main__":
    main()
