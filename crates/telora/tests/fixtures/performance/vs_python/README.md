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

## Latest Baseline (Milestone 3: scalar unboxing + unboxed specialization)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.653 | 0.552 | **12.04x faster** | 1.613 | **4.12x faster** | 5.3 | 4,469,581 |
| `adt_records` | `3849104` | 13.550 | 2.747 | **4.93x faster** | 7.114 | **1.90x faster** | 8.1 | 5,509,959 |
| `checked_ctor` | `5755121` | 11.658 | 3.163 | **3.69x faster** | 11.257 | **1.04x faster** | 6.8 | 5,389,912 |
| `collections_pipeline` | `17673216` | 3.784 | 2.797 | **1.35x faster** | 4.401 | 1.16x slower | 13.5 | 5,972,388 |
| `json_codec` | `280000` | 7.272 | 3.585 | **2.03x faster** | 34.188 | 4.70x slower | 17.1 | 9,754,105 |
| `text_regex` | `2000` | 0.983 | 0.821 | **1.20x faster** | 0.456 | **2.16x faster** | 7.9 | 1,378,882 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 84.3 | 33.3 | 2.0 | 6.7 |
| `adt_records` | 90.5 | 37.6 | 2.0 | 6.3 |
| `checked_ctor` | 89.3 | 36.8 | 1.9 | 5.8 |
| `collections_pipeline` | 82.2 | 42.0 | 10.0 | 10.0 |
| `json_codec` | 84.5 | 61.7 | 10.5 | 27.1 |
| `text_regex` | 78.1 | 37.1 | 6.7 | 7.0 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + hoist (`56e01e1b`) | `json_codec` R1 (`7cc0cde8`) | Pure-WasmGC JSON + DFA (`5a471017`) | M1 (`77f4c4a9`) | M2 (`e1af6de5`) | M3: scalar unboxing | Total speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | 5.476 | 5.500 | 5.471 | 4.363 | **2.797** | **11.94x** |
| `json_codec` | 153.690 | 116.286 | 56.581 | 4.068 | 4.081 | 3.589 | **3.585** | **42.87x** |
| `text_regex` | 11.012 | 4.994 | 4.983 | 1.266 | 1.142 | 1.097 | **0.821** | **13.41x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 5.047 | 5.076 | 3.796 | **0.552** | **9.22x** |
| `adt_records` | 6.338 | 6.338 | 6.359 | 6.341 | 6.390 | 4.831 | **2.747** | **2.31x** |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 5.444 | 5.498 | 5.013 | **3.163** | **1.72x** |

## Remaining Optimization Targets

1. **`collections_pipeline` (1.46x slower than Python)**: boxed `Int` elements in arrays/tuples/dicts + persistent copying + `consume_fuel`.
2. **`text_regex` (1.29x slower than Python)**: `try_interpolate_fast` per-iteration array allocations + `consume_fuel`.
