#!/usr/bin/env python3
"""PROTOTYPE: throwaway, not production code. Do not port line by line.

Question: what should kuiper's output look like once it reports live
progress (downloads, phases, results)? It should grow out of the v1 design
(two-space indent, `› ↑ + - ↓ ⚙ ✓ ! ✗`, dim metadata, one status line)
instead of replacing it.

Three variants play the same scenes. Switch between them with ←/→:

  A  Status line   One temporary line changes through each phase. Only the
                   results stay on screen. This is the smallest change from v1.
  B  Live plan     The change list is the progress display. Each row shows its
                   own bar, then turns into the final result row.
  C  Phase ledger  Finished phases stay as dim one-line entries with timings.
                   Active downloads show under a header.

Piped/CI output (no TTY) is the same for every variant. Toggle it with `p`.

Run:
  python3 dev/prototypes/output.py                 interactive switcher
  python3 dev/prototypes/output.py --snapshot      mid + final frames, as text
  python3 dev/prototypes/output.py --snapshot --scene add --variant B --color
"""

from __future__ import annotations

import argparse
import os
import random
import re
import shutil
import sys
import time
from dataclasses import dataclass, field

# ── style ────────────────────────────────────────────────────────────────

COLOR = True


def _sgr(code: str, s: str) -> str:
    return f"\x1b[{code}m{s}\x1b[0m" if COLOR and s else s


def bold(s: str) -> str:
    return _sgr("1", s)


def dim(s: str) -> str:
    return _sgr("2", s)


def green(s: str) -> str:
    return _sgr("32", s)


def cyan(s: str) -> str:
    return _sgr("36", s)


def red(s: str) -> str:
    return _sgr("31", s)


def yellow(s: str) -> str:
    return _sgr("33", s)


STEP, UP, ADD, REM, FETCH, DONE, WARN, ERR, SERVICE = "›", "↑", "+", "-", "↓", "✓", "!", "✗", "⚙"
SYM_COLOR = {UP: yellow, ADD: green, REM: red}

ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


def vlen(s: str) -> int:
    return len(ANSI.sub("", s))


def pad(s: str, w: int) -> str:
    return s + " " * max(0, w - vlen(s))


def rpad(s: str, w: int) -> str:
    return " " * max(0, w - vlen(s)) + s


def truncate(s: str, w: int) -> str:
    if vlen(s) <= w:
        return s
    out, n, i = [], 0, 0
    while i < len(s):
        m = ANSI.match(s, i)
        if m:
            out.append(m.group())
            i = m.end()
            continue
        if n + 1 >= w:
            break
        out.append(s[i])
        n += 1
        i += 1
    return "".join(out) + "…" + ("\x1b[0m" if COLOR else "")


def plural(n: int, word: str) -> str:
    return f"{n:,} {word}{'' if n == 1 else 'es' if word.endswith(('s', 'x', 'ch', 'sh')) else 's'}"


def _unit(b: float) -> tuple[str, float]:
    for u, d in (("GB", 1e9), ("MB", 1e6), ("kB", 1e3)):
        if b >= d * 0.995:
            return u, d
    return "B", 1


def _num(x: float) -> str:
    return f"{x:.1f}" if x < 9.95 else f"{x:.0f}"


def size(b: float) -> str:
    u, d = _unit(b)
    return f"{_num(b / d)} {u}"


def pair(done: float, total: float) -> str:
    """`4.1 / 8.3 MB`: the done part is padded so the line doesn't jitter."""
    u, d = _unit(total)
    t = _num(total / d)
    return f"{rpad(_num(min(done, total) / d), len(t))} / {t} {u}"


def eta(s: float) -> str:
    s = int(s + 0.5)
    return f"{s}s" if s < 60 else f"{s // 60}m {s % 60:02d}s"


def bar(frac: float, w: int, paint=cyan) -> str:
    filled = max(0.0, min(1.0, frac)) * w
    full = int(filled)
    half = 1 if filled - full >= 0.5 and full < w else 0
    return paint("━" * full + ("╸" if half else "")) + dim("─" * (w - full - half))


def sep(*parts: str) -> str:
    return dim(" · ").join(dim(p) for p in parts if p)


# ── terminal: committed lines above, one live region below ───────────────


class Term:
    """What `ui::Live` + `Stream` would become: lines are committed above a
    live region of any height, which is erased and redrawn in one write."""

    def __init__(self, *, tty: bool, verbose: bool, interactive: bool, width: int, speed: float = 1.0):
        self.tty, self.verbose, self.interactive = tty, verbose, interactive
        self.width, self.speed = width, speed
        self.lines: list[str] = []
        self.live_lines: list[str] = []
        self.drawn = 0
        self.clock = 0.0
        self.mid: list[str] | None = None

    def _erase(self) -> str:
        if not self.drawn:
            return ""
        s = "\r" + (f"\x1b[{self.drawn - 1}A" if self.drawn > 1 else "") + "\x1b[J"
        self.drawn = 0
        return s

    def _draw(self) -> str:
        if not self.live_lines:
            return ""
        self.drawn = len(self.live_lines)
        return "\n".join(truncate("  " + l.rstrip(), self.width - 1) for l in self.live_lines)

    def _out(self, s: str) -> None:
        if self.interactive and s:
            sys.stdout.write(s)
            sys.stdout.flush()

    def line(self, text: str = "") -> None:
        text = ("  " + text).rstrip() if text else ""
        self._out(self._erase() + text + "\n" + self._draw())
        self.lines.append(text)

    def live(self, lines: list[str]) -> None:
        if not self.tty:
            return
        buf = self._erase()
        self.live_lines = lines
        self._out(buf + self._draw())

    def tick(self, dt: float) -> None:
        self.clock += dt
        if self.interactive:
            time.sleep(dt / self.speed)

    def check_mid(self, frac: float) -> None:
        if self.mid is None and frac >= 0.5:
            self.mid = self.snapshot()

    def snapshot(self) -> list[str]:
        return self.lines + ["  " + l for l in self.live_lines]


# ── simulated data ───────────────────────────────────────────────────────


@dataclass
class P:
    name: str
    size: float
    owner: str = ""  # the requested package this path belongs to; "" = dependency


@dataclass
class Ch:
    sym: str
    attr: str
    ver: str
    detail: str = ""


@dataclass
class Res:
    total: int
    fetch: list[P]
    present: int

    @property
    def bytes(self) -> float:
        return sum(p.size for p in self.fetch)

    @property
    def disk(self) -> float:
        return self.bytes * 3.7  # NarSize vs FileSize, roughly


class Sim:
    """8 workers sharing a jittery link; the same numbers kuiper would have
    from narinfo FileSize + a counting reader in nar::realise."""

    def __init__(self, paths: list[P], bw: float, cap: float, jobs: int = 8, fail_at: float | None = None):
        self.queue = list(paths)
        self.count = len(paths)
        self.total = sum(p.size for p in paths)
        self.done = 0.0
        self.active: list[list] = []
        self.finished: list[P] = []
        self.just: list[P] = []
        self.t = 0.0
        self.rate = 0.0
        self.bw, self.cap, self.jobs = bw, cap, jobs
        self.fail_at, self.failed = fail_at, None
        self.rng = random.Random(7)
        self.wobble = 1.0

    def frac(self) -> float:
        return self.done / self.total if self.total else 1.0

    def eta(self) -> float | None:
        return (self.total - self.done) / self.rate if self.rate > 0 else None

    def owners(self) -> dict[str, tuple[float, float]]:
        acc: dict[str, list[float]] = {}

        def add(p: P, got: float) -> None:
            a = acc.setdefault(p.owner, [0.0, 0.0])
            a[0] += got
            a[1] += p.size

        for p in self.finished:
            add(p, p.size)
        for p, got in self.active:
            add(p, got)
        for p in self.queue:
            add(p, 0)
        return {k: (v[0], v[1]) for k, v in acc.items()}

    def run(self, dt: float = 0.05):
        while self.queue or self.active:
            while len(self.active) < self.jobs and self.queue:
                self.active.append([self.queue.pop(0), 0.0])
            self.wobble = min(1.25, max(0.6, self.wobble + self.rng.uniform(-0.07, 0.07)))
            share = min(self.bw * self.wobble * dt / len(self.active), self.cap * dt)
            moved = 0.0
            for a in self.active:
                got = min(share, a[0].size - a[1])
                a[1] += got
                moved += got
            self.done += moved
            self.t += dt
            inst = moved / dt
            self.rate = inst if self.rate == 0 else self.rate * 0.9 + inst * 0.1
            self.just = [a[0] for a in self.active if a[1] >= a[0].size]
            self.active = [a for a in self.active if a[1] < a[0].size]
            self.finished += self.just
            if self.fail_at and self.frac() >= self.fail_at:
                self.failed = max(self.active, key=lambda a: a[0].size)[0]
                yield self
                return
            yield self


@dataclass
class Problem:
    headline: str
    reasons: list[str] = field(default_factory=list)
    fixes: list[tuple[str, str]] = field(default_factory=list)


def draw_problem(ui: Term, p: Problem) -> None:
    """Unchanged from ui.rs `block`."""
    ui.line(f"{red(ERR)} {p.headline}")
    for r in p.reasons:
        ui.line(f"  {r}")
    if p.fixes:
        ui.line()
        w = max(len(s) for s, _ in p.fixes)
        for say, run in p.fixes:
            ui.line(f"  {dim(pad(say, w))}  {bold(run)}")


# ── shared row grammar (v1's change list) ────────────────────────────────


def widths(changes: list[Ch]) -> tuple[int, int, int]:
    nw = max([len(c.attr) for c in changes] + [12]) + 2
    vw = max([len(c.ver) for c in changes] + [6]) + 2
    details = [len(c.detail) for c in changes if c.detail]
    dw = max(details + [16]) + 2 if details else 14
    return nw, vw, dw


def row(c: Ch, nw: int, vw: int, tail: str = "") -> str:
    return f"{SYM_COLOR[c.sym](c.sym)} {pad(bold(c.attr), nw)}{pad(dim(c.ver), vw)}{tail}"


def own_size(res: Res | None, attr: str) -> float:
    return sum(p.size for p in res.fetch if p.owner == attr) if res else 0


def would_line(res: Res) -> str:
    return dim(f"Would download {size(res.bytes)}, {size(res.disk)} on disk")


def fetched_line(p: P) -> str:
    """`-v`: v1's `Stream::fetched`, one per finished path."""
    return f"{cyan(FETCH)} {p.name}  {dim(size(p.size))}"


# ── variants ─────────────────────────────────────────────────────────────


class Base:
    key = "?"
    name = "?"

    def resolving(self, ui: Term, n: int) -> None:
        ui.live([f"{cyan(STEP)} Resolving {dim(plural(n, 'path'))}"])

    def resolved(self, ui: Term, res: Res, secs: float) -> None:
        ui.live([])

    def plan(self, ui: Term, changes: list[Ch], res: Res | None, dry: bool) -> None:
        if dry:
            ui.line(dim("Would apply:"))
        nw, vw, _ = widths(changes)
        for c in changes:
            ui.line(row(c, nw, vw, dim(c.detail)))
        if dry and res:
            ui.line(would_line(res))

    def transfer(self, ui: Term, label: str, done: float, total: float, rate: float) -> None:
        ui.live([f"{cyan(FETCH)} {label}  {bar(done / total, 20)}  {dim(pair(done, total))}"])

    def transfer_end(self, ui: Term, past: str, total: float, secs: float) -> None:
        ui.live([])

    def downloading(self, ui: Term, s: Sim) -> None:
        raise NotImplementedError

    def downloaded(self, ui: Term, s: Sim, secs: float) -> None:
        ui.live([])

    def building(self, ui: Term, n: int) -> None:
        ui.live([f"{cyan(SERVICE)} Building generation {n}"])

    def built(self, ui: Term, n: int, secs: float) -> None:
        pass

    def phase(self, ui: Term, sym: str, text: str) -> None:
        ui.live([f"{cyan(sym)} {text}"])

    def phase_end(self, ui: Term, sym: str, past: str, secs: float) -> None:
        ui.live([])

    def warn(self, ui: Term, msg: str) -> None:
        ui.line(f"{yellow(WARN)} {msg}")

    def done(self, ui: Term, n: int, secs: float, s: Sim | None) -> None:
        ui.live([])
        extra = f"{size(s.total)} in {secs:.1f}s" if s and s.total else f"{secs:.1f}s"
        ui.line(f"{green(DONE)} Activated generation {n} {dim(f'({extra})')}")

    def fail(self, ui: Term, p: Problem) -> None:
        ui.live([])
        draw_problem(ui, p)


class A(Base):
    key, name = "A", "Status line"

    def downloading(self, ui: Term, s: Sim) -> None:
        e = s.eta()
        meta = sep(pair(s.done, s.total), f"{size(s.rate)}/s", eta(e) if e and e >= 1 else "")
        ui.live([f"{cyan(FETCH)} Downloading {dim(f'{len(s.finished)}/{s.count}')}  {bar(s.frac(), 24)}  {meta}"])


class B(Base):
    key, name = "B", "Live plan"

    def __init__(self) -> None:
        self.changes: list[Ch] = []
        self.res: Res | None = None
        self.rows_live = False
        self.deferred: list[str] = []

    @staticmethod
    def _bar(got: float, total: float, dw: int) -> str:
        return bar(got / total, min(dw - 2, 22)) + "  " + dim(pair(got, total))

    def _rows(self, s: Sim | None, settled: bool = False) -> list[str]:
        nw, vw, dw = widths(self.changes)
        prog = s.owners() if s else {}

        def got_of(owner: str, total: float) -> float:
            return total if settled else prog.get(owner, (0.0, total))[0]

        out = []
        for c in self.changes:
            total = own_size(self.res, c.attr)
            got = got_of(c.attr, total)
            if total == 0 or got >= total:
                tail = pad(dim(c.detail), dw) + rpad(dim(size(total)) if total else "", 8)
            else:
                tail = self._bar(got, total, dw)
            out.append(row(c, nw, vw, tail))
        deps = [p for p in (self.res.fetch if self.res else []) if not p.owner]
        if deps:
            total = sum(p.size for p in deps)
            got = got_of("", total)
            n = len(deps)
            label = dim(f"· {n} {'dependency' if n == 1 else 'dependencies'}")
            tail = pad("", dw) + rpad(dim(size(total)), 8) if got >= total else self._bar(got, total, dw)
            out.append(f"{pad(label, nw + vw + 2)}{tail}")
        return out

    def plan(self, ui: Term, changes: list[Ch], res: Res | None, dry: bool) -> None:
        self.changes, self.res = changes, res
        if dry or not res or not res.fetch:
            if dry:
                ui.line(dim("Would apply:"))
            for r in self._rows(None, settled=True):
                ui.line(r)
            if dry and res:
                ui.line(would_line(res))
            return
        self.rows_live = True
        ui.live(self._rows(None))

    def downloading(self, ui: Term, s: Sim) -> None:
        e = s.eta()
        foot = f"{cyan(FETCH)} " + sep(pair(s.done, s.total), f"{size(s.rate)}/s", f"{eta(e)} left" if e and e >= 1 else "")
        ui.live(self._rows(s) + [foot])

    def downloaded(self, ui: Term, s: Sim, secs: float) -> None:
        self.final = self._rows(s, settled=True)

    def building(self, ui: Term, n: int) -> None:
        rows = self.final if self.rows_live else []
        ui.live(rows + [f"{cyan(SERVICE)} Building generation {n}"])

    def warn(self, ui: Term, msg: str) -> None:
        # Keep the plan block whole: warnings land under it, not above it.
        if self.rows_live:
            self.deferred.append(f"{yellow(WARN)} {msg}")
        else:
            super().warn(ui, msg)

    def done(self, ui: Term, n: int, secs: float, s: Sim | None) -> None:
        if self.rows_live:
            rows = self.final
            ui.live([])
            for r in rows:
                ui.line(r)
            for w in self.deferred:
                ui.line(w)
        ui.live([])
        extra = f"{size(s.total)} in {secs:.1f}s" if s and s.total else f"{secs:.1f}s"
        ui.line(f"{green(DONE)} Activated generation {n} {dim(f'({extra})')}")


class C(Base):
    key, name = "C", "Phase ledger"
    COL = 46

    def _ledger(self, ui: Term, sym: str, text: str, secs: float) -> None:
        ui.line(pad(dim(f"{sym} {text}"), self.COL) + dim(f"{secs:.1f}s"))

    def plan(self, ui: Term, changes: list[Ch], res: Res | None, dry: bool) -> None:
        if dry:
            ui.line(dim("Would apply:"))
        nw, vw, dw = widths(changes)
        for c in changes:
            sz = own_size(res, c.attr)
            ui.line(row(c, nw, vw, pad(dim(c.detail), dw) + rpad(dim(size(sz)) if sz else "", 8)))
        if dry and res:
            ui.line(would_line(res))

    def transfer_end(self, ui: Term, past: str, total: float, secs: float) -> None:
        ui.live([])
        self._ledger(ui, FETCH, f"{past} · {size(total)}", secs)

    def downloading(self, ui: Term, s: Sim) -> None:
        e = s.eta()
        meta = sep(pair(s.done, s.total), f"{size(s.rate)}/s", eta(e) if e and e >= 1 else "")
        lines = [f"{cyan(FETCH)} Downloading {dim(f'{len(s.finished)}/{s.count}')}  {bar(s.frac(), 20)}  {meta}"]
        for p, got in s.active[:4]:
            lines.append(f"  {pad(dim(truncate(p.name, 26)), 26)}  {bar(got / p.size, 10, paint=lambda x: x)}  {dim(rpad(pair(got, p.size), 13))}")
        if len(s.active) > 4:
            lines.append(dim(f"  + {len(s.active) - 4} more"))
        ui.live(lines)

    def downloaded(self, ui: Term, s: Sim, secs: float) -> None:
        ui.live([])
        self._ledger(ui, FETCH, f"Downloaded {s.count} paths · {size(s.total)}", secs)

    def built(self, ui: Term, n: int, secs: float) -> None:
        ui.live([])
        if secs > 0.15:  # a phase nobody saw isn't worth a ledger line
            self._ledger(ui, SERVICE, f"Built generation {n}", secs)

    def phase_end(self, ui: Term, sym: str, past: str, secs: float) -> None:
        ui.live([])
        self._ledger(ui, sym, past, secs)

    def done(self, ui: Term, n: int, secs: float, s: Sim | None) -> None:
        ui.live([])
        ui.line(f"{green(DONE)} Activated generation {n} {dim(f'({secs:.1f}s)')}")


class Plain(Base):
    """No TTY (pipe, CI log): one line per phase, no redraws, a heartbeat
    line every 10s on long downloads so CI doesn't think we hung."""

    key, name = "-", "piped"

    def __init__(self) -> None:
        self.next_beat = 10.0

    def transfer(self, ui, label, done, total, rate):
        if done == 0:
            ui.line(f"{cyan(FETCH)} {label}")

    def downloading(self, ui: Term, s: Sim) -> None:
        if not s.finished and len(s.active) and s.t <= 0.051:
            ui.line(f"{cyan(FETCH)} Downloading {plural(s.count, 'path')} {dim(f'({size(s.total)})')}")
        if s.t >= self.next_beat:
            self.next_beat += 10
            ui.line(f"{cyan(FETCH)} {int(s.frac() * 100)}%  {sep(pair(s.done, s.total), f'{size(s.rate)}/s')}")

    def building(self, ui: Term, n: int) -> None:
        ui.line(f"{cyan(SERVICE)} Building generation {n}")

    def phase(self, ui: Term, sym: str, text: str) -> None:
        pass

    def phase_end(self, ui: Term, sym: str, past: str, secs: float) -> None:
        ui.line(f"{cyan(sym)} {past}")


VARIANTS = [A, B, C]

# ── scenes ───────────────────────────────────────────────────────────────


def resolve(v: Base, ui: Term, res: Res, waves: list[int]) -> None:
    t0 = ui.clock
    for n in waves:
        v.resolving(ui, n)
        ui.tick(0.16)
    v.resolved(ui, res, ui.clock - t0)


def download(v: Base, ui: Term, sim: Sim) -> Sim:
    t0 = ui.clock
    for s in sim.run():
        if ui.verbose:
            for p in s.just:
                ui.line(fetched_line(p))
        if s.failed:
            return s
        v.downloading(ui, s)
        ui.check_mid(s.frac())
        ui.tick(0.05)
    v.downloaded(ui, sim, ui.clock - t0)
    return sim


def build(v: Base, ui: Term, n: int, warnings: list[str] = (), secs: float = 0.3) -> None:
    t0 = ui.clock
    # Like the v1 status line, don't draw anything for work under ~150ms.
    ui.tick(min(secs, 0.15))
    if secs > 0.15:
        v.building(ui, n)
    for w in warnings:
        ui.tick(0.08)
        v.warn(ui, w)
    ui.tick(max(0.0, secs - 0.15))
    v.built(ui, n, ui.clock - t0)


ADD_CHANGES = [
    Ch(ADD, "bat", "0.25.0", "bin: bat"),
    Ch(ADD, "fd", "10.2.0", "bin: fd"),
    Ch(ADD, "ripgrep", "14.1.1", "bin: rg"),
]
ADD_FETCH = [
    P("bat-0.25.0", 2.93e6, "bat"),
    P("ripgrep-14.1.1", 1.87e6, "ripgrep"),
    P("fd-10.2.0", 1.12e6, "fd"),
    P("openssl-3.4.1", 2.31e6),
    P("libgit2-1.9.0", 1.04e6),
    P("pcre2-10.44", 0.91e6),
    P("oniguruma-6.9.10", 0.31e6),
    P("libssh2-1.11.1", 0.26e6),
    P("zlib-1.3.1", 0.12e6),
    P("libgcc-14.2.1", 0.08e6),
    P("http-parser-2.9.4", 0.04e6),
    P("bat-0.25.0-man", 0.02e6, "bat"),
]

CLANG_CHANGES = [Ch(ADD, "clang_19", "19.1.7", "bin: clang, clang++, clangd, +9 · dev")]
CLANG_FETCH = [
    P("llvm-19.1.7-lib", 121e6),
    P("clang-19.1.7-lib", 98e6, "clang_19"),
    P("clang-19.1.7", 44e6, "clang_19"),
    P("llvm-19.1.7", 39e6),
    P("compiler-rt-libc-19.1.7", 18e6),
    P("z3-4.13.4-lib", 9.8e6),
    P("clang-19.1.7-dev", 6.1e6, "clang_19"),
    P("libxml2-2.13.5", 1.1e6),
    P("ncurses-6.5", 0.9e6),
    P("libffi-3.4.6", 0.06e6),
]


def scene_add(v: Base, ui: Term) -> None:
    t0 = ui.clock
    res = Res(23, ADD_FETCH, 11)
    resolve(v, ui, res, [3, 11, 19, 23])
    v.plan(ui, ADD_CHANGES, res, False)
    sim = download(v, ui, Sim(ADD_FETCH, bw=4.2e6, cap=1.6e6))
    build(v, ui, 6, ["Skipping fd because /usr/bin already provides it. Use --force to expose the kuiper copy."])
    v.done(ui, 6, ui.clock - t0, sim)


def scene_big(v: Base, ui: Term) -> None:
    t0 = ui.clock
    res = Res(41, CLANG_FETCH, 31)
    resolve(v, ui, res, [4, 17, 33, 41])
    v.plan(ui, CLANG_CHANGES, res, False)
    sim = download(v, ui, Sim(CLANG_FETCH, bw=24e6, cap=9e6))
    build(v, ui, 7, secs=0.5)
    v.done(ui, 7, ui.clock - t0, sim)


def scene_upgrade(v: Base, ui: Term) -> None:
    t0 = ui.clock
    cat, rate, done = 9.6e6, 11e6, 0.0
    tc = ui.clock
    while done < cat:
        v.transfer(ui, "Refreshing the catalog", done, cat, rate)
        done = min(cat, done + rate * 0.05 * random.Random(int(done)).uniform(0.7, 1.2))
        ui.tick(0.05)
    v.transfer_end(ui, "Refreshed the catalog", cat, ui.clock - tc)
    v.warn(ui, "nodejs_18 is absent from the catalog. Keeping the installed version.")
    changes = [
        Ch(UP, "bat", "0.24.0 → 0.25.0"),
        Ch(UP, "neovim", "0.10.3 → 0.10.4"),
        Ch(UP, "ripgrep", "14.1.0 → 14.1.1"),
        Ch(UP, "uv", "0.5.21 → 0.6.3"),
    ]
    fetch = [
        P("uv-0.6.3", 14.8e6, "uv"),
        P("neovim-unwrapped-0.10.4", 11.2e6, "neovim"),
        P("glibc-2.40-66", 8.6e6),
        P("bat-0.25.0", 2.93e6, "bat"),
        P("tree-sitter-0.24.6", 1.9e6),
        P("ripgrep-14.1.1", 1.87e6, "ripgrep"),
        P("luajit-2.1.1736781742", 0.6e6),
        P("libuv-1.50.0", 0.2e6),
        P("neovim-0.10.4", 0.03e6, "neovim"),
    ]
    res = Res(64, fetch, 55)
    resolve(v, ui, res, [9, 38, 64])
    v.plan(ui, changes, res, False)
    sim = download(v, ui, Sim(fetch, bw=16e6, cap=5e6))
    build(v, ui, 8, secs=0.35)
    v.done(ui, 8, ui.clock - t0, sim)


def scene_remove(v: Base, ui: Term) -> None:
    t0 = ui.clock
    v.plan(ui, [Ch(REM, "fd", "10.2.0")], None, False)
    build(v, ui, 9, secs=0.06)
    v.done(ui, 9, ui.clock - t0 + 0.04, None)


def scene_dry(v: Base, ui: Term) -> None:
    res = Res(41, CLANG_FETCH, 31)
    resolve(v, ui, res, [4, 17, 33, 41])
    v.plan(ui, CLANG_CHANGES, res, True)


def scene_fail(v: Base, ui: Term) -> None:
    res = Res(41, CLANG_FETCH, 31)
    resolve(v, ui, res, [4, 17, 33, 41])
    v.plan(ui, CLANG_CHANGES, res, False)
    sim = download(v, ui, Sim(CLANG_FETCH, bw=24e6, cap=9e6, fail_at=0.62))
    kept = len(sim.finished)
    v.fail(
        ui,
        Problem(
            f"Could not download {sim.failed.name}",
            ["cache.nixos.org: connection reset by peer", "Nothing changed. Generation 6 is still active."],
            [(f"Retry; {plural(kept, 'finished download')} are kept:", "kpx add clang_19")],
        ),
    )


def scene_gc(v: Base, ui: Term) -> None:
    t0 = ui.clock
    for n in (212, 640, 1013, 1204):
        v.phase(ui, STEP, f"Scanning the store {dim(plural(n, 'path'))}")
        ui.tick(0.14)
    v.phase_end(ui, STEP, "Scanned 1,204 store paths", ui.clock - t0)
    dead = [
        ("llvm-18.1.8-lib", 412e6),
        ("clang-18.1.8-lib", 331e6),
        ("clang-18.1.8", 152e6),
        ("llvm-18.1.8", 131e6),
        ("compiler-rt-libc-18.1.8", 61e6),
        ("neovim-unwrapped-0.10.3", 38e6),
    ] + [(f"dep-{i}", 2.1e6) for i in range(35)]
    total = sum(s for _, s in dead)
    nw = 18
    ui.line(f"{red(REM)} {pad(bold('generation 3'), nw)}{dim('9 packages')}")
    ui.line(f"{red(REM)} {pad(bold('generation 4'), nw)}{dim('10 packages')}")
    tr = ui.clock
    for i, (name, sz) in enumerate(dead, 1):
        if ui.verbose:
            ui.line(f"{red(REM)} {name}  {dim(size(sz))}")
        if not isinstance(v, Plain):
            ui.live([f"{red(REM)} Removing {dim(f'{i}/{len(dead)}')}  {bar(i / len(dead), 20, paint=red)}"])
        ui.check_mid(i / len(dead))
        ui.tick(0.025)
    ui.live([])
    ui.line(f"{red(REM)} {pad(bold(plural(len(dead), 'store path')), nw)}{dim(size(total))}")
    ui.line(f"{green(DONE)} Freed {size(total)} {dim(f'({ui.clock - t0:.1f}s)')}")


def scene_generations(v: Base, ui: Term) -> None:
    gens = [
        (9, "today 13:24", 11, [(REM, "fd")]),
        (8, "today 13:22", 12, [(UP, "bat, neovim, ripgrep, uv")]),
        (7, "today 13:20", 12, [(ADD, "clang_19")]),
        (6, "today 13:18", 11, [(ADD, "bat, fd, ripgrep")]),
        (5, "Dec 2", 8, [(ADD, "jq"), (REM, "htop")]),
        (4, "Nov 28", 8, [(UP, "8 packages")]),
    ]
    for n, when, count, diff in gens:
        cur = n == 9
        dot = green("●") if cur else " "
        label = bold(str(n)) if cur else str(n)
        d = "  ".join(f"{SYM_COLOR[s](s)} {what}" for s, what in diff)
        ui.line(f"{dot} {label}  {pad(dim(when), 14)}{pad(dim(plural(count, 'package')), 13)}{d}")


def scene_list(v: Base, ui: Term) -> None:
    pkgs = [
        ("bat", "0.25.0", "bin: bat", 6.1e6),
        ("clang_19", "19.1.7", "bin: clang, clang++, clangd, +9 · dev", 1.13e9),
        ("jq", "1.7.1", "bin: jq", 1.4e6),
        ("neovim", "0.10.4", "bin: nvim", 41e6),
        ("openssl", "3.4.1", "bin: openssl · dev", 9.2e6),
        ("ripgrep", "14.1.1", "bin: rg", 5.2e6),
        ("sdl3", "3.2.4", "dev", 7.7e6),
        ("uv", "0.6.3", "bin: uv, uvx", 48e6),
    ]
    nw = max(len(p[0]) for p in pkgs) + 4
    vw = max(len(p[1]) for p in pkgs) + 2
    dw = min(max(len(p[2]) for p in pkgs), 30) + 2
    for name, ver, summary, sz in pkgs:
        ui.line(f"{pad(bold(name), nw)}{pad(dim(ver), vw)}{pad(dim(truncate(summary, dw - 2)), dw)}{rpad(dim(size(sz)), 7)}")
    ui.line(dim(f"{plural(len(pkgs), 'package')} · {size(sum(p[3] for p in pkgs))} on disk"))


@dataclass
class Scene:
    key: str
    cmd: str
    run: callable
    speed: float = 1.0
    static: bool = False


SCENES = [
    Scene("add", "kpx add ripgrep fd bat", scene_add, 0.9),
    Scene("big", "kpx add clang_19", scene_big, 3.0),
    Scene("upgrade", "kpx upgrade", scene_upgrade, 1.0),
    Scene("remove", "kpx rm fd", scene_remove, 1.0),
    Scene("dry-run", "kpx add -n clang_19", scene_dry, 1.0),
    Scene("fail", "kpx add clang_19", scene_fail, 3.0),
    Scene("gc", "kpx gc", scene_gc, 1.0),
    Scene("generations", "kpx generations", scene_generations, static=True),
    Scene("list", "kpx list", scene_list, static=True),
]


def play(scene: Scene, vcls, *, piped: bool, verbose: bool, interactive: bool, width: int) -> Term:
    ui = Term(tty=not piped, verbose=verbose, interactive=interactive, width=width, speed=scene.speed)
    v = Plain() if piped else vcls()
    scene.run(v, ui)
    ui.live([])
    return ui


# ── snapshot mode ────────────────────────────────────────────────────────


def snapshot(args) -> None:
    global COLOR
    COLOR = args.color
    scenes = [s for s in SCENES if not args.scene or s.key == args.scene]
    variants = [v for v in VARIANTS if not args.variant or v.key == args.variant.upper()]
    for sc in scenes:
        print(f"\n━━ {sc.key}  $ {sc.cmd}{'  (piped)' if args.piped else ''}{'  -v' if args.verbose else ''}")
        for vcls in [None] if (sc.static or args.piped) else variants:
            ui = play(sc, vcls or A, piped=args.piped, verbose=args.verbose, interactive=False, width=args.width)
            tag = "shared" if vcls is None else f"{vcls.key} · {vcls.name}"
            if ui.mid:
                print(f"\n  ┄┄ {tag}: halfway")
                print("\n".join(ui.mid))
            print(f"\n  ┄┄ {tag}: final")
            print("\n".join(ui.lines))


# ── interactive switcher ─────────────────────────────────────────────────


def interactive(args) -> None:
    import termios

    fd = sys.stdin.fileno()
    old = termios.tcgetattr(fd)
    new = termios.tcgetattr(fd)
    new[3] &= ~(termios.ECHO | termios.ICANON)
    new[6][termios.VMIN], new[6][termios.VTIME] = 1, 0
    vi = next((i for i, v in enumerate(VARIANTS) if args.variant and v.key == args.variant.upper()), 0)
    si = next((i for i, s in enumerate(SCENES) if s.key == args.scene), 0)
    piped, verbose = args.piped, args.verbose
    try:
        termios.tcsetattr(fd, termios.TCSADRAIN, new)
        while True:
            sc, vcls = SCENES[si], VARIANTS[vi]
            width = shutil.get_terminal_size((100, 30)).columns
            sys.stdout.write("\x1b[2J\x1b[H\x1b[?25l\n")
            note = dim("   # 2>&1 | cat, no TTY") if piped else ""
            sys.stdout.write(f"  {dim('$')} {sc.cmd}{' -v' if verbose else ''}{note}\n")
            play(sc, vcls, piped=piped, verbose=verbose, interactive=True, width=width)
            pill = f"\x1b[7m ‹  {vcls.key} · {vcls.name}  › \x1b[0m"
            if sc.static or piped:
                pill = f"\x1b[7m   {'piped (all variants)' if piped else 'shared by all variants'}   \x1b[0m"
            help_ = dim(
                f"scene {si + 1}/{len(SCENES)} {sc.key}  ·  ↑↓ scene  ←→ variant  r replay  "
                f"p piped:{'on' if piped else 'off'}  v verbose:{'on' if verbose else 'off'}  q quit"
            )
            sys.stdout.write(f"\n\n  {pill}  {help_}\x1b[?25h")
            sys.stdout.flush()
            termios.tcflush(fd, termios.TCIFLUSH)
            k = os.read(fd, 8)
            if k in (b"q", b"\x1b", b"\x03"):
                break
            if k == b"\x1b[C":
                vi = (vi + 1) % len(VARIANTS)
            elif k == b"\x1b[D":
                vi = (vi - 1) % len(VARIANTS)
            elif k == b"\x1b[B":
                si = (si + 1) % len(SCENES)
            elif k == b"\x1b[A":
                si = (si - 1) % len(SCENES)
            elif k == b"p":
                piped = not piped
            elif k == b"v":
                verbose = not verbose
            elif k.lower() in (b"a", b"b", b"c"):
                vi = "abc".index(k.decode().lower())
            elif k.isdigit() and 1 <= int(k) <= len(SCENES):
                si = int(k) - 1
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, old)
        sys.stdout.write("\x1b[?25h\n")


def main() -> None:
    ap = argparse.ArgumentParser(description="PROTOTYPE: kuiper output variants")
    ap.add_argument("--snapshot", action="store_true", help="print halfway + final frames as text")
    ap.add_argument("--scene", choices=[s.key for s in SCENES])
    ap.add_argument("--variant", choices=["A", "B", "C", "a", "b", "c"])
    ap.add_argument("--piped", action="store_true", help="simulate no TTY")
    ap.add_argument("--verbose", "-v", action="store_true")
    ap.add_argument("--color", action="store_true", help="keep colour in --snapshot")
    ap.add_argument("--width", type=int, default=100)
    args = ap.parse_args()
    if args.snapshot or not sys.stdin.isatty():
        snapshot(args)
    else:
        interactive(args)


if __name__ == "__main__":
    main()
