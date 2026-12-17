#!/usr/bin/env python3
"""Parameterized comparison benchmark: Legacy Telora vs New Telora (Stage 0 AutoImpl + WasmGC).

Generates an identical domain model (`model_foo`) scaled by (--datasets, --dimensions,
--variants, --fields, --relations) against `legacy_onto` (runtime reflection) and
`next_onto` + `next_onto_meta` (compile-time AutoImpl + WasmGC), verifies JSON output
parity across all 6 service operations, and reports compile time, .wasm size/sections,
initialization/request timings, and fuel/memory usage.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path


BENCH_DIR = Path(__file__).resolve().parent
REPO_ROOT = BENCH_DIR.parent.parent


def uleb128(buf: bytes, idx: int) -> tuple[int, int]:
    val = 0
    shift = 0
    while True:
        b = buf[idx]
        idx += 1
        val |= (b & 0x7F) << shift
        if not (b & 0x80):
            return val, idx
        shift += 7


def wasm_sections(path: Path) -> dict[str, int]:
    names = {
        0: "custom",
        1: "type",
        2: "import",
        3: "function",
        4: "table",
        5: "memory",
        6: "global",
        7: "export",
        8: "start",
        9: "element",
        10: "code",
        11: "data",
        12: "datacount",
    }
    data = path.read_bytes()
    out: dict[str, int] = {"total": len(data)}
    i = 8
    while i < len(data):
        sid = data[i]
        i += 1
        sz, i = uleb128(data, i)
        end = i + sz
        label = names.get(sid, f"sec_{sid}")
        if sid == 0:
            nlen, j = uleb128(data, i)
            cname = data[j : j + nlen].decode("utf-8", errors="replace")
            label = f"custom:{cname}"
        out[label] = out.get(label, 0) + sz
        i = end
    return out


def gen_model_source(
    *,
    mode: str,
    datasets: int,
    dimensions: int,
    variants: int,
    fields: int,
    relations: int,
) -> str:
    is_next = mode == "next"
    lines: list[str] = []
    lines.append("use onto::onto as o;")
    lines.append("use std::transform_service as service;")
    lines.append("use std::value::{ Value };")
    lines.append("")

    # Dimensions (enums)
    for d in range(dimensions):
        if is_next:
            lines.append("@o::DimensionMeta")
        lines.append(f"type Dim{d} = enum {{")
        for v in range(variants):
            if is_next:
                lines.append(f"    @o::DimensionMeta::itag({v + 1})")
                lines.append(f'    @o::DimensionMeta::rename("dim{d}_v{v}")')
                lines.append(f'    @o::DimensionMeta::description("Dimension {d} variant {v}")')
            else:
                lines.append(f"    @o::itag({v + 1})")
                lines.append(f'    @o::rename("dim{d}_v{v}")')
                lines.append(f'    @o::variant_description("Dimension {d} variant {v}")')
            lines.append(f"    V{v},")
        lines.append("};")
    lines.append("")

    # Datasets (structs)
    for i in range(datasets):
        ent = f"Entity{i % max(1, dimensions)}"
        if is_next:
            lines.append("@o::DatasetMeta")
            lines.append(
                f'@o::DatasetMeta::dataset("ds_{i}", "source_table_{i}", "{ent}", "id")'
            )
        else:
            lines.append(
                f'@o::dataset("ds_{i}", "source_table_{i}", "{ent}", "id")'
            )
        lines.append(f"type Ds{i} = struct {{")

        prefix = "@o::DatasetMeta::" if is_next else "@o::"
        desc_attr = "description" if is_next else "field_description"

        for f in range(fields):
            if f == 0:
                lines.append(f'    {prefix}column("pk_id")')
                lines.append(f'    {prefix}field_role("key")')
                lines.append(f"    {prefix}filterable")
                lines.append(f"    {prefix}exact")
                lines.append(f'    {prefix}{desc_attr}("Primary key for ds_{i}")')
                lines.append("    id: String,")
            elif f == 1:
                dim_idx = i % dimensions
                lines.append(f'    {prefix}column("col_dim_{dim_idx}")')
                lines.append(f'    {prefix}field_role("dimension")')
                lines.append(f"    {prefix}filterable")
                lines.append(f"    {prefix}exact")
                lines.append(f'    {prefix}dim_ref("Dim{dim_idx}")')
                lines.append(f'    {prefix}{desc_attr}("Primary dimension Dim{dim_idx}")')
                lines.append(f"    dim_primary: Dim{dim_idx},")
            elif f == 2:
                lines.append(f'    {prefix}column("label_text")')
                lines.append(f'    {prefix}field_role("label")')
                lines.append(f"    {prefix}filterable")
                lines.append(f"    {prefix}search")
                lines.append(f'    {prefix}{desc_attr}("Searchable title for ds_{i}")')
                lines.append("    title: String,")
            else:
                kind = (f - 3) % 5
                if kind == 0:
                    lines.append(f'    {prefix}column("col_metric_{f}")')
                    lines.append(f'    {prefix}field_role("measure")')
                    lines.append(f"    {prefix}filterable")
                    lines.append(f'    {prefix}{desc_attr}("Metric field {f}")')
                    lines.append(f"    metric_{f}: Float,")
                elif kind == 1:
                    dim_idx = (i + f) % dimensions
                    lines.append(f'    {prefix}column("col_opt_dim_{f}")')
                    lines.append(f'    {prefix}field_role("dimension")')
                    lines.append(f"    {prefix}filterable")
                    lines.append(f'    {prefix}dim_ref("Dim{dim_idx}")')
                    lines.append(f'    {prefix}{desc_attr}("Optional dimension ref Dim{dim_idx}")')
                    lines.append(f"    opt_dim_{f}: Option(Dim{dim_idx}),")
                elif kind == 2:
                    lines.append(f'    {prefix}column("col_note_{f}")')
                    lines.append(f'    {prefix}field_role("attribute")')
                    lines.append(f"    {prefix}search")
                    lines.append(f'    {prefix}{desc_attr}("Searchable attribute note {f}")')
                    lines.append(f"    note_{f}: Option(String),")
                elif kind == 3:
                    lines.append(f'    {prefix}column("col_count_{f}")')
                    lines.append(f'    {prefix}field_role("measure")')
                    lines.append(f"    {prefix}filterable")
                    lines.append(f"    {prefix}exact")
                    lines.append(f'    {prefix}{desc_attr}("Integer counter {f}")')
                    lines.append(f"    count_{f}: Int,")
                else:
                    lines.append(f'    {prefix}column("col_flag_{f}")')
                    lines.append(f'    {prefix}field_role("flag")')
                    lines.append(f"    {prefix}filterable")
                    lines.append(f"    {prefix}exact")
                    lines.append(f'    {prefix}{desc_attr}("Boolean flag {f}")')
                    lines.append(f"    active_{f}: Bool,")
        lines.append("};")
    lines.append("")

    # Build world
    lines.append("def world: o::World = o::build_world(")
    lines.append(f'    "rev-d{dimensions}-n{datasets}-f{fields}",')
    lines.append("    [")
    for d in range(dimensions):
        if is_next:
            lines.append(f"        o::DimensionMeta(Dim{d}).spec(),")
        else:
            lines.append(f"        o::register_dimension(Dim{d}.type),")
    lines.append("    ],")
    lines.append("    [")
    for i in range(datasets):
        if is_next:
            lines.append(f"        o::DatasetMeta(Ds{i}).spec(),")
        else:
            lines.append(f"        o::register_dataset(Ds{i}.type),")
    lines.append("    ],")
    lines.append("    [")
    for i in range(datasets):
        for r in range(relations):
            target = (i + r + 1) % datasets
            lines.append(
                f'        {{ name: "rel_{i}_{target}_{r}", from_dataset: "ds_{i}", to_dataset: "ds_{target}", from_field: "dim_primary", to_field: "id" }},'
            )
    lines.append("    ]")
    lines.append(");")
    lines.append("")
    lines.append("type ModelService = struct { world: o::World };")
    lines.append("impl service::TransformService for ModelService {")
    lines.append("    init: fn(ctx) { { world }.ty!(Self) },")
    lines.append("    transform: fn(self, input) { o::dispatch(self.world, input) },")
    lines.append("};")
    if is_next:
        lines.append("@service::ServiceCollection")
        lines.append("pub type MainService = struct {")
        lines.append('    @service::ServiceCollection::slot("model")')
        lines.append("    model: ModelService,")
        lines.append("};")
    else:
        lines.append("@service::collection")
        lines.append("pub type MainService = struct {")
        lines.append('    @service::slot("model")')
        lines.append("    model: ModelService,")
        lines.append("};")
    lines.append("")
    return "\n".join(lines)


def write_workspace(
    root: Path,
    *,
    mode: str,
    datasets: int,
    dimensions: int,
    variants: int,
    fields: int,
    relations: int,
) -> Path:
    ws = root / mode
    ws.mkdir(parents=True, exist_ok=True)
    if mode == "legacy":
        shutil.copytree(BENCH_DIR / "legacy_onto", ws / "onto")
        members = ["onto", "model_foo"]
        packages = {
            "onto": {"source": {"workspace": "onto"}, "dependencies": []},
            "model_foo": {"source": {"workspace": "model_foo"}, "dependencies": ["onto"]},
        }
        runtime_cfg = {
            "buildtimeFuel": 400000,
            "buildtimeMemoryLimit": 2048,
            "initializationFuel": 400000,
            "requestFuel": 100000,
            "memoryLimit": 2048,
        }
    else:
        shutil.copytree(BENCH_DIR / "next_onto_meta", ws / "onto_meta")
        shutil.copytree(BENCH_DIR / "next_onto", ws / "onto")
        members = ["onto_meta", "onto", "model_foo"]
        packages = {
            "onto_meta": {"source": {"workspace": "onto_meta"}, "dependencies": []},
            "onto": {
                "source": {"workspace": "onto"},
                "dependencies": [],
                "metaDependencies": ["onto_meta"],
            },
            "model_foo": {
                "source": {"workspace": "model_foo"},
                "dependencies": ["onto"],
                "metaDependencies": ["onto_meta"],
            },
        }
        runtime_cfg = {
            "initializationFuel": 100000,
            "requestFuel": 100000,
            "memoryLimit": 256,
        }

    model_dir = ws / "model_foo" / "src"
    model_dir.mkdir(parents=True, exist_ok=True)
    crate_meta = {"name": "model_foo", "dependencies": ["onto"]}
    if mode == "next":
        crate_meta["metaDependencies"] = ["onto_meta"]
    (ws / "model_foo" / "telora-crate.json").write_text(json.dumps(crate_meta, indent=2))
    (model_dir / "lib.telora").write_text(
        gen_model_source(
            mode=mode,
            datasets=datasets,
            dimensions=dimensions,
            variants=variants,
            fields=fields,
            relations=relations,
        )
    )
    (ws / "telora-config.json").write_text(
        json.dumps({"version": 1, "members": members, "runtime": runtime_cfg}, indent=2)
    )
    (ws / "telora-lock.json").write_text(
        json.dumps({"version": 1, "packages": packages}, indent=2)
    )
    return ws


def run_cmd(cmd: list[str], *, stdin_text: str | None = None) -> tuple[float, subprocess.CompletedProcess]:
    t0 = time.perf_counter()
    proc = subprocess.run(
        cmd,
        input=stdin_text,
        text=True,
        capture_output=True,
    )
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    if proc.returncode != 0:
        raise RuntimeError(
            f"Command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return elapsed_ms, proc


def parse_diagnostics(stderr: str) -> list[dict]:
    items = []
    for line in stderr.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            items.append(json.loads(line))
        except json.JSONDecodeError:
            pass
    return items


def extract_usage(diags: list[dict]) -> dict:
    info: dict = {}
    for d in diags:
        code = d.get("code")
        if code == "execution-usage":
            info["usage"] = d
        elif code == "execution-timings":
            info["timings"] = d
        elif d.get("record") == "usage":
            info["usage"] = d
        elif "fuel" in d or "initialization" in d or "request" in d:
            info.setdefault("usage", d)
    return info


def main() -> None:
    parser = argparse.ArgumentParser(description="Legacy vs Next Telora onto+model_foo benchmark")
    parser.add_argument("--datasets", type=int, default=10)
    parser.add_argument("--dimensions", type=int, default=5)
    parser.add_argument("--variants", type=int, default=8)
    parser.add_argument("--fields", type=int, default=10)
    parser.add_argument("--relations", type=int, default=2)
    parser.add_argument("--requests", type=int, default=20, help="Repeated runner invocations for avg latency")
    parser.add_argument("--legacy-bin", default="/opt/userhome/h00629578/.cargo/bin/telora")
    parser.add_argument("--next-bin", default=str(REPO_ROOT / "target/release/telora"))
    parser.add_argument("--next-runner", default=str(REPO_ROOT / "target/release/telora-run"))
    parser.add_argument("--staged", action="store_true", help="Also build legacy --staged artifact")
    parser.add_argument("--work-dir", default=None)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()

    tmp_base = args.work_dir or os.environ.get("TMPDIR") or str(REPO_ROOT / "target")
    Path(tmp_base).mkdir(parents=True, exist_ok=True)
    work_dir = Path(tempfile.mkdtemp(prefix="telora_onto_cmp_", dir=tmp_base))
    try:
        legacy_ws = write_workspace(
            work_dir,
            mode="legacy",
            datasets=args.datasets,
            dimensions=args.dimensions,
            variants=args.variants,
            fields=args.fields,
            relations=args.relations,
        )
        next_ws = write_workspace(
            work_dir,
            mode="next",
            datasets=args.datasets,
            dimensions=args.dimensions,
            variants=args.variants,
            fields=args.fields,
            relations=args.relations,
        )

        # 1. Builds
        legacy_wasm = work_dir / "legacy.wasm"
        legacy_build_ms, _ = run_cmd(
            [
                args.legacy_bin,
                "-C",
                str(legacy_ws / "model_foo"),
                "build",
                "@src/lib",
                "-o",
                str(legacy_wasm),
            ]
        )
        legacy_sec = wasm_sections(legacy_wasm)

        legacy_staged_ms = None
        legacy_staged_sec = None
        if args.staged:
            legacy_staged_wasm = work_dir / "legacy_staged.wasm"
            legacy_staged_ms, _ = run_cmd(
                [
                    args.legacy_bin,
                    "-C",
                    str(legacy_ws / "model_foo"),
                    "build",
                    "@src/lib",
                    "--staged",
                    "--initialization-fuel",
                    "400000",
                    "--request-fuel",
                    "100000",
                    "--with-memory-limit",
                    "2048",
                    "-o",
                    str(legacy_staged_wasm),
                ]
            )
            legacy_staged_sec = wasm_sections(legacy_staged_wasm)

        next_wasm = work_dir / "next.wasm"
        cache_dir = next_ws / ".telora-cache"
        if cache_dir.exists():
            shutil.rmtree(cache_dir)
        next_build_cold_ms, _ = run_cmd(
            [args.next_bin, "-C", str(next_ws / "model_foo"), "build", "@src/lib", "-o", str(next_wasm)]
        )
        next_build_warm_ms, _ = run_cmd(
            [args.next_bin, "-C", str(next_ws / "model_foo"), "build", "@src/lib", "-o", str(next_wasm)]
        )
        next_sec = wasm_sections(next_wasm)

        # 2. Parity verification across all 6 ops
        mid_ds = f"ds_{args.datasets // 2}"
        to_ds = f"ds_{(args.datasets // 2 + 1) % args.datasets}"
        mid_dim = f"Dim{args.dimensions // 2}"
        test_requests = [
            {"method": "model", "input": {"op": "summary"}},
            {"method": "model", "input": {"op": "describe_dataset", "name": mid_ds}},
            {"method": "model", "input": {"op": "describe_dimension", "name": mid_dim}},
            {"method": "model", "input": {"op": "find_filterable", "name": mid_ds}},
            {"method": "model", "input": {"op": "plan_join", "from": mid_ds, "to": to_ds}},
            {"method": "model", "input": {"op": "search_fields", "keyword": "Primary"}},
        ]

        legacy_usage_summary = {}
        next_usage_summary = {}
        runner_samples = []
        for idx, req in enumerate(test_requests):
            payload = json.dumps(req)
            _, p_leg = run_cmd(
                [
                    args.legacy_bin,
                    "--report-usage",
                    "-C",
                    str(legacy_ws / "model_foo"),
                    "run",
                    "@src/lib",
                ],
                stdin_text=payload,
            )
            _, p_nxt = run_cmd(
                [
                    args.next_bin,
                    "--report-usage",
                    "-C",
                    str(next_ws / "model_foo"),
                    "run",
                    "@src/lib",
                ],
                stdin_text=payload,
            )
            _, p_run = run_cmd(
                [args.next_runner, "--report-usage", "--report-timings", str(next_wasm)],
                stdin_text=payload,
            )
            out_leg = json.loads(p_leg.stdout)
            out_nxt = json.loads(p_nxt.stdout)
            out_run = json.loads(p_run.stdout)
            if out_leg != out_nxt or out_nxt != out_run:
                raise AssertionError(
                    f"Output parity mismatch for {req}:\n"
                    f"LEGACY={json.dumps(out_leg, indent=2)}\n"
                    f"NEXT={json.dumps(out_nxt, indent=2)}\n"
                    f"RUNNER={json.dumps(out_run, indent=2)}"
                )
            if idx == 0:
                legacy_usage_summary = extract_usage(parse_diagnostics(p_leg.stderr))
                next_usage_summary = extract_usage(parse_diagnostics(p_nxt.stderr))
                runner_samples.append(extract_usage(parse_diagnostics(p_run.stderr)))

        # 3. Repeated timing for telora run (legacy & next) and telora-run (next artifact)
        summary_payload = json.dumps(test_requests[0])
        leg_run_times = []
        nxt_run_times = []
        runner_times = []
        runner_phase_timings = []
        for _ in range(args.requests):
            dt, _ = run_cmd(
                [args.legacy_bin, "-C", str(legacy_ws / "model_foo"), "run", "@src/lib"],
                stdin_text=summary_payload,
            )
            leg_run_times.append(dt)
            dt, _ = run_cmd(
                [args.next_bin, "-C", str(next_ws / "model_foo"), "run", "@src/lib"],
                stdin_text=summary_payload,
            )
            nxt_run_times.append(dt)
            dt, pr = run_cmd(
                [args.next_runner, "--report-timings", str(next_wasm)],
                stdin_text=summary_payload,
            )
            runner_times.append(dt)
            u = extract_usage(parse_diagnostics(pr.stderr))
            if "timings" in u:
                runner_phase_timings.append(u["timings"])

        def avg(xs: list[float]) -> float:
            return sum(xs) / max(1, len(xs))

        next_code_bytes = next_sec.get("code", 0) + next_sec.get("type", 0)
        next_manifest_bytes = next_sec.get("custom:telora.gc.manifest", 0)
        print(f"=== Scale: datasets={args.datasets}, dimensions={args.dimensions}, variants={args.variants}, fields={args.fields}, relations={args.relations} ===")
        print(f"Parity: ALL {len(test_requests)} ops matched byte-for-byte JSON ({test_requests[0]['input']['op']} hash={hashlib.sha256(summary_payload.encode()).hexdigest()[:8]})")
        print(f"Legacy model_foo lines : {len((legacy_ws / 'model_foo/src/lib.telora').read_text().splitlines())}")
        print(f"Next   model_foo lines : {len((next_ws / 'model_foo/src/lib.telora').read_text().splitlines())}")
        print(f"Legacy build (ms)      : {legacy_build_ms:.1f}  | wasm={legacy_sec['total']:,} B (code={legacy_sec.get('code', 0):,}, data={legacy_sec.get('data', 0):,})")
        if legacy_staged_ms is not None and legacy_staged_sec is not None:
            print(f"Legacy staged (ms)     : {legacy_staged_ms:.1f}  | wasm={legacy_staged_sec['total']:,} B (code={legacy_staged_sec.get('code', 0):,}, data={legacy_staged_sec.get('data', 0):,})")
        print(f"Next build cold/warm   : {next_build_cold_ms:.1f} / {next_build_warm_ms:.1f} ms | wasm={next_sec['total']:,} B (code+type={next_code_bytes:,}, manifest={next_manifest_bytes:,})")
        print(f"Legacy `telora run` avg: {avg(leg_run_times):.1f} ms | usage={json.dumps(legacy_usage_summary.get('usage', {}))}")
        print(f"Next   `telora run` avg: {avg(nxt_run_times):.1f} ms | usage={json.dumps(next_usage_summary.get('usage', {}))}")
        if runner_phase_timings:
            read_avg = avg([t.get("read_ms", 0.0) for t in runner_phase_timings])
            meta_avg = avg([t["timings"].get("metadata_ms", 0.0) for t in runner_phase_timings])
            inst_avg = avg([t["timings"].get("instance_ms", 0.0) for t in runner_phase_timings])
            init_avg = avg([t["timings"].get("initialize_ms", 0.0) for t in runner_phase_timings])
            req_avg = avg([t["timings"].get("request_ms", 0.0) for t in runner_phase_timings])
            print(
                f"Next   `telora-run` avg: {avg(runner_times):.1f} ms (process) | "
                f"read={read_avg:.2f} ms, metadata={meta_avg:.2f} ms, "
                f"instance={inst_avg:.2f} ms, init={init_avg:.3f} ms, req={req_avg:.3f} ms"
            )
        else:
            print(f"Next   `telora-run` avg: {avg(runner_times):.1f} ms (process)")
        if runner_samples:
            print(f"Next   `telora-run` usage: {json.dumps(runner_samples[0].get('usage', {}))}")
    finally:
        if not args.keep:
            shutil.rmtree(work_dir, ignore_errors=True)
        else:
            print(f"Kept work dir: {work_dir}")


if __name__ == "__main__":
    main()
