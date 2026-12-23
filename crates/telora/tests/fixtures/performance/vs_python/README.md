# Python 3.12 vs Telora WasmGC vs Telora JS Runtime Baseline

Opt-in runtime performance benchmark comparing:

- **Python 3.12 (stdlib)**: idiomatic `dataclasses(slots=True)`, `match`, `list`/`dict`, `json`, `re`.
- **Telora WasmGC (`OptLevel::Speed`)**: precompiled via `GcCompiled::compile_transient`, warmed in-process with `GcSession::eval` (`fuel_budget = 500_000_000`).
- **Telora JS (Node 24 V8)**: same `.telora` sources compiled via `telora-js` and warmed in-process with `node_runner.mjs`.
- **Cold CLI**: `target/release/telora -C ... eval @src/<case>:result` vs `python3 bench.py --run-one <case>`.

All runners assert identical integer checksums across every workload.

## How to Run

```bash
cargo build --release -p telora -p telora-js --example bench_vs_python
python3 crates/telora/tests/fixtures/performance/vs_python/bench.py \
  --samples 7 --warmup 2 \
  --json-out crates/telora/tests/fixtures/performance/vs_python/results.json
```

Useful flags: `--case <name>` (repeatable), `--no-cold`, `--cold-samples <N>`.

## Initial Baseline (`3169d682`)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.692 | 5.090 | **1.31x faster** | 1.615 | **4.14x faster** | 4.7 | 10,490,018 |
| `adt_records` | `3849104` | 13.603 | 6.338 | **2.15x faster** | 7.159 | **1.90x faster** | 6.9 | 9,840,196 |
| `checked_ctor` | `5755121` | 11.729 | 5.453 | **2.15x faster** | 11.255 | **1.04x faster** | 6.1 | 8,760,149 |
| `collections_pipeline` | `17673216` | 3.796 | 33.385 | 8.79x slower | 3.497 | **1.09x faster** | 14.2 | 8,493,637 |
| `json_codec` | `280000` | 7.167 | 153.690 | 21.45x slower | 34.343 | 4.79x slower | 13.6 | 4,801,899 |
| `text_regex` | `2000` | 0.955 | 11.012 | 11.53x slower | 0.449 | **2.13x faster** | 6.7 | 818,629 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 83.5 | 39.5 | 2.0 | 7.7 |
| `adt_records` | 89.6 | 42.5 | 2.1 | 8.3 |
| `checked_ctor` | 92.4 | 41.2 | 2.0 | 7.4 |
| `collections_pipeline` | 81.5 | 81.3 | 9.1 | 11.3 |
| `json_codec` | 84.4 | 230.3 | 10.5 | 36.7 |
| `text_regex` | 78.6 | 47.2 | 6.9 | 7.6 |

## Key Takeaways

- **ADTs, records & `@check` (`adt_records`, `checked_ctor`)**: WasmGC is already **2.15x faster** than Python 3.12.
- **Tight scalar loop (`scalar_loop`)**: WasmGC beats Python (**1.31x**), while Node 24 JS hits **4.14x** (WasmGC pays per-step boxing and `consume_fuel` overhead).
- **Primary WasmGC optimization targets**:
  1. `json_codec` (**21.45x slower**): full provenance `Value` tree materialization + Host ABI round-trips per decode (direct typed decoding or streaming decoder would eliminate most of this).
  2. `text_regex` (**11.53x slower**, while Node JS is **2.13x faster**): Host ABI crossing + UTF-8 copy on every `regex::is_match` call.
  3. `collections_pipeline` (**8.79x slower**, while Node JS is **1.09x faster**): boxed `Int` elements in arrays/tuples/dicts + persistent copying + closure dispatch.
- **Cold CLI**: For compute-bound modules, `telora eval` is ~**2x faster** than `python3` cold startup (39–47 ms vs 79–92 ms).
