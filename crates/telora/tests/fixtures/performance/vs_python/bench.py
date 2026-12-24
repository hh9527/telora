#!/usr/bin/env python3
"""Steady-state & cold CLI runtime baseline: Python 3.12 vs Telora WasmGC vs Telora JS."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Callable

MOD = 1_000_000_007
PAYLOAD = '{"id":42,"name":"alice","tags":["alpha","beta","gamma"],"score":95}'
TEXT_RE = re.compile(r"^item-\d+-ok$")


@dataclass(slots=True)
class Point:
    x: int
    y: int


@dataclass(slots=True)
class Circle:
    r: int


@dataclass(slots=True)
class Rect:
    p: Point


@dataclass(slots=True)
class Order:
    qty: int
    price: int

    def __post_init__(self) -> None:
        if not (self.qty > 0 and self.price >= 0):
            raise ValueError(f"invalid order: {self.qty}")


@dataclass(slots=True)
class Record:
    id: int
    name: str
    tags: list[str]
    score: int


def py_scalar_loop() -> int:
    acc = 1
    for idx in range(50_000, 0, -1):
        acc = (acc * 31 + idx) % MOD
    return acc


def py_adt_records() -> int:
    acc = 0
    for idx in range(20_000, 0, -1):
        if idx % 2 == 0:
            shape = Circle(idx % 17 + 1)
        else:
            shape = Rect(Point(idx % 13 + 1, idx % 19 + 1))
        match shape:
            case Circle(r=r):
                a = r * r * 3
            case Rect(p=p):
                a = p.x * p.y
        acc = (acc + a) % MOD
    return acc


def py_checked_ctor() -> int:
    acc = 0
    for idx in range(20_000, 0, -1):
        o = Order(qty=idx % 11 + 1, price=idx % 97)
        acc = (acc + o.qty * o.price) % MOD
    return acc


def py_collections_pipeline() -> int:
    base = [1]
    for _ in range(10):
        base = base + base

    arr_sum = 0
    for rounds in range(20, 0, -1):
        mapped = [i * 3 + x + rounds for i, x in enumerate(base)]
        kept = [x for x in mapped if x % 2 == 0]
        total = sum(kept)
        arr_sum = (arr_sum + total) % MOD

    table = {f"k-{n}": n * 7 for n in range(256, 0, -1)}
    dict_sum = 0
    for idx in range(2_048):
        dict_sum = (dict_sum + table.get(f"k-{idx % 256 + 1}", 0)) % MOD
    return (arr_sum + dict_sum) % MOD


def py_json_codec() -> int:
    acc = 0
    for _ in range(2_000):
        raw = json.loads(PAYLOAD)
        if not (
            isinstance(raw, dict)
            and isinstance(raw.get("id"), int)
            and isinstance(raw.get("name"), str)
            and isinstance(raw.get("tags"), list)
            and all(isinstance(t, str) for t in raw["tags"])
            and isinstance(raw.get("score"), int)
        ):
            raise ValueError("decode failed")
        rec = Record(id=raw["id"], name=raw["name"], tags=raw["tags"], score=raw["score"])
        acc += rec.id + rec.score + len(rec.tags)
    return acc


def py_json_stringify() -> int:
    acc = 0
    for _ in range(20):
        for left in range(100, 0, -1):
            obj = {
                "id": 42 + left,
                "name": "alice",
                "tags": ["alpha", "beta", "gamma"],
                "score": 95,
            }
            acc += len(json.dumps(obj, separators=(",", ":"), sort_keys=True))
    return acc


def py_json_encode() -> int:
    acc = 0
    for _ in range(20):
        for left in range(100, 0, -1):
            rec = Record(id=42 + left, name="alice", tags=["alpha", "beta", "gamma"], score=95)
            obj = {"id": rec.id, "name": rec.name, "score": rec.score, "tags": rec.tags}
            acc += len(json.dumps(obj, separators=(",", ":")))
    return acc


def py_text_regex() -> int:
    acc = 0
    for idx in range(1, 2_001):
        text = f"item-{idx}-ok"
        if TEXT_RE.match(text):
            acc += 1
    return acc


CASES: dict[str, Callable[[], int]] = {
    "scalar_loop": py_scalar_loop,
    "adt_records": py_adt_records,
    "checked_ctor": py_checked_ctor,
    "collections_pipeline": py_collections_pipeline,
    "json_codec": py_json_codec,
    "json_stringify": py_json_stringify,
    "json_encode": py_json_encode,
    "text_regex": py_text_regex,
}


def median_ms(samples: list[float]) -> float:
    return statistics.median(samples)


def run_cmd_lines(cmd: list[str]) -> list[dict]:
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]


def git_head(repo_root: Path) -> str:
    proc = subprocess.run(
        ["git", "rev-parse", "--short", "HEAD"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.stdout.strip() if proc.returncode == 0 else "unknown"


def cpu_model() -> str:
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        for line in cpuinfo.read_text(errors="ignore").splitlines():
            if line.lower().startswith("model name"):
                return line.split(":", 1)[1].strip()
    return platform.processor() or platform.machine()


def node_version() -> str:
    proc = subprocess.run(["node", "--version"], capture_output=True, text=True, check=False)
    return proc.stdout.strip() if proc.returncode == 0 else "missing"


def fmt_ratio(py_ms: float, other_ms: float) -> str:
    if other_ms <= 0:
        return "-"
    ratio = py_ms / other_ms
    if ratio >= 1.0:
        return f"**{ratio:.2f}x faster**"
    return f"{1.0 / ratio:.2f}x slower"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=7)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--cold-samples", type=int, default=3)
    parser.add_argument("--no-cold", action="store_true")
    parser.add_argument("--case", action="append", choices=list(CASES))
    parser.add_argument("--run-one", choices=list(CASES), help="internal cold-run mode")
    parser.add_argument("--json-out", type=Path)
    args = parser.parse_args()

    if args.run_one is not None:
        print(CASES[args.run_one]())
        return 0

    here = Path(__file__).resolve().parent
    repo_root = here.parents[5]
    rust_bin = repo_root / "target/release/examples/bench_vs_python"
    telora_bin = repo_root / "target/release/telora"
    if not rust_bin.is_file():
        raise SystemExit(
            f"missing {rust_bin}; build with:\n"
            "  cargo build --release -p telora-js --example bench_vs_python"
        )

    selected = args.case or list(CASES)

    with tempfile.TemporaryDirectory(prefix="telora-vs-py-") as tmp:
        js_dir = Path(tmp)
        rust_cmd = [
            str(rust_bin),
            "--src-dir",
            str(here / "src"),
            "--emit-js-dir",
            str(js_dir),
            "--warmup",
            str(args.warmup),
            "--samples",
            str(args.samples),
        ]
        for c in selected:
            rust_cmd.extend(["--case", c])
        wasm_rows = {r["case"]: r for r in run_cmd_lines(rust_cmd)}

        node_cmd = [
            "node",
            str(here / "node_runner.mjs"),
            str(js_dir),
            str(args.warmup),
            str(args.samples),
            *selected,
        ]
        node_rows = {r["case"]: r for r in run_cmd_lines(node_cmd)}

    results = []
    for name in selected:
        fn = CASES[name]
        py_res = 0
        for _ in range(args.warmup):
            py_res = fn()
        py_times = []
        for _ in range(args.samples):
            t0 = time.perf_counter()
            py_res = fn()
            py_times.append((time.perf_counter() - t0) * 1000.0)
        py_eval_ms = median_ms(py_times)

        w = wasm_rows[name]
        n = node_rows[name]
        if not (w["result"] == n["result"] == py_res):
            raise AssertionError(
                f"{name} checksum mismatch: wasm={w['result']} js={n['result']} py={py_res}"
            )

        row = {
            "case": name,
            "result": py_res,
            "python_eval_ms": round(py_eval_ms, 4),
            "wasm_eval_ms": round(w["wasm_eval_ms"], 4),
            "node_eval_ms": round(n["node_eval_ms"], 4),
            "py_over_wasm": round(py_eval_ms / max(w["wasm_eval_ms"], 1e-9), 3),
            "py_over_node": round(py_eval_ms / max(n["node_eval_ms"], 1e-9), 3),
            "frontend_ms": round(w["frontend_ms"], 3),
            "wasm_compile_ms": round(w["wasm_compile_ms"], 3),
            "wasm_bytes": w["wasm_bytes"],
            "js_compile_ms": round(w["js_compile_ms"], 3),
            "js_bytes": w["js_bytes"],
            "fuel": w["fuel"],
        }

        if not args.no_cold and telora_bin.is_file():
            # Warmup once
            for cmd in (
                [sys.executable, str(here / "bench.py"), "--run-one", name],
                [str(telora_bin), "-C", str(here), "eval", f"@src/{name}:result"],
            ):
                p = subprocess.run(cmd, capture_output=True, text=True, check=True)
                if int(json.loads(p.stdout)) != py_res:
                    raise AssertionError(f"cold checksum mismatch for {name}: {cmd}")

            py_cold = []
            telora_cold = []
            for _ in range(args.cold_samples):
                t0 = time.perf_counter()
                subprocess.run(
                    [sys.executable, str(here / "bench.py"), "--run-one", name],
                    capture_output=True,
                    text=True,
                    check=True,
                )
                py_cold.append((time.perf_counter() - t0) * 1000.0)

                t0 = time.perf_counter()
                subprocess.run(
                    [str(telora_bin), "-C", str(here), "eval", f"@src/{name}:result"],
                    capture_output=True,
                    text=True,
                    check=True,
                )
                telora_cold.append((time.perf_counter() - t0) * 1000.0)

            row["python_cold_ms"] = round(median_ms(py_cold), 3)
            row["telora_cold_ms"] = round(median_ms(telora_cold), 3)

        results.append(row)

    meta = {
        "commit": git_head(repo_root),
        "cpu": cpu_model(),
        "os": f"{platform.system()} {platform.release()} {platform.machine()}",
        "python": platform.python_version(),
        "node": node_version(),
        "warmup": args.warmup,
        "samples": args.samples,
        "cold_samples": 0 if args.no_cold else args.cold_samples,
    }

    print(
        f"Environment: commit={meta['commit']} | cpu={meta['cpu']} | "
        f"os={meta['os']} | python={meta['python']} | node={meta['node']}"
    )
    print()
    print("| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |")
    print("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for r in results:
        print(
            f"| `{r['case']}` | `{r['result']}` | {r['python_eval_ms']:.3f} | "
            f"{r['wasm_eval_ms']:.3f} | {fmt_ratio(r['python_eval_ms'], r['wasm_eval_ms'])} | "
            f"{r['node_eval_ms']:.3f} | {fmt_ratio(r['python_eval_ms'], r['node_eval_ms'])} | "
            f"{r['wasm_bytes']/1024:.1f} | {r['fuel']:,} |"
        )

    if any("telora_cold_ms" in r for r in results):
        print()
        print("| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |")
        print("| --- | ---: | ---: | ---: | ---: |")
        for r in results:
            print(
                f"| `{r['case']}` | {r['python_cold_ms']:.1f} | {r['telora_cold_ms']:.1f} | "
                f"{r['frontend_ms']:.1f} | {r['wasm_compile_ms']:.1f} |"
            )

    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(
            json.dumps({"meta": meta, "results": results}, indent=2) + "\n"
        )
        print(f"\nSaved JSON baseline to {args.json_out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
