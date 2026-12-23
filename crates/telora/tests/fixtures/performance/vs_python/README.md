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

## Latest Baseline (Milestone 2: direct static calls + inline array HOFs)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.747 | 3.796 | **1.78x faster** | 1.605 | **4.20x faster** | 5.0 | 9,482,000 |
| `adt_records` | `3849104` | 13.545 | 4.831 | **2.80x faster** | 7.185 | **1.89x faster** | 7.1 | 8,676,178 |
| `checked_ctor` | `5755121` | 11.767 | 5.013 | **2.35x faster** | 11.256 | **1.05x faster** | 6.4 | 8,436,131 |
| `collections_pipeline` | `17673216` | 3.748 | 4.363 | 1.16x slower | 3.900 | 1.04x slower | 13.9 | 7,930,682 |
| `json_codec` | `280000` | 7.262 | 3.589 | **2.02x faster** | 35.367 | 4.87x slower | 16.5 | 9,907,081 |
| `text_regex` | `2000` | 0.980 | 1.097 | 1.12x slower | 0.454 | **2.16x faster** | 7.2 | 1,496,141 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 81.9 | 37.4 | 2.0 | 7.8 |
| `adt_records` | 89.5 | 41.1 | 2.1 | 8.0 |
| `checked_ctor` | 88.9 | 39.8 | 1.9 | 8.4 |
| `collections_pipeline` | 80.9 | 47.4 | 8.9 | 13.1 |
| `json_codec` | 85.2 | 61.6 | 10.5 | 26.8 |
| `text_regex` | 79.1 | 35.7 | 6.7 | 7.2 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + interp + hoist (`56e01e1b`) | `json_codec` R1 (`7cc0cde8`) | Pure-WasmGC JSON + DFA (`5a471017`) | M1: zero-alloc + const globals (`77f4c4a9`) | M2: direct calls + inline HOFs | Total speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | 5.476 | 5.500 | 5.471 | **4.363** | **7.65x** |
| `json_codec` | 153.690 | 116.286 | 56.581 | 4.068 | 4.081 | **3.589** | **42.82x** |
| `text_regex` | 11.012 | 4.994 | 4.983 | 1.266 | 1.142 | **1.097** | **10.04x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 5.047 | 5.076 | **3.796** | **1.34x** |
| `adt_records` | 6.338 | 6.338 | 6.359 | 6.341 | 6.390 | **4.831** | **1.31x** |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 5.444 | 5.498 | **5.013** | **1.09x** |

## Remaining Optimization Targets

1. **`collections_pipeline` (1.46x slower than Python)**: boxed `Int` elements in arrays/tuples/dicts + persistent copying + `consume_fuel`.
2. **`text_regex` (1.29x slower than Python)**: `try_interpolate_fast` per-iteration array allocations + `consume_fuel`.
