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

## Latest Baseline (Milestone 5: pure-WasmGC `json::stringify` + direct `json::encode` + pure-WasmGC `string::length`)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.736 | 0.538 | **12.52x faster** | 1.615 | **4.17x faster** | 5.3 | 4,469,581 |
| `adt_records` | `3849104` | 13.502 | 2.741 | **4.93x faster** | 7.169 | **1.88x faster** | 8.1 | 5,509,959 |
| `checked_ctor` | `5755121` | 11.662 | 3.127 | **3.73x faster** | 11.386 | **1.02x faster** | 6.8 | 5,389,912 |
| `collections_pipeline` | `17673216` | 3.750 | 2.799 | **1.34x faster** | 4.008 | 1.07x slower | 13.5 | 5,972,388 |
| `json_codec` | `280000` | 7.080 | 2.209 | **3.20x faster** | 34.168 | 4.83x slower | 20.0 | 6,160,105 |
| `json_stringify` | `134860` | 8.345 | 4.628 | **1.80x faster** | 31.621 | 3.79x slower | 11.0 | 10,566,546 |
| `json_encode` | `134860` | 8.741 | 2.699 | **3.24x faster** | 6.505 | **1.34x faster** | 11.3 | 7,178,685 |
| `text_regex` | `2000` | 0.963 | 0.804 | **1.20x faster** | 0.449 | **2.14x faster** | 7.9 | 1,378,882 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 84.7 | 32.5 | 1.9 | 6.6 |
| `adt_records` | 91.7 | 36.7 | 1.9 | 6.8 |
| `checked_ctor` | 90.4 | 35.7 | 1.8 | 5.6 |
| `collections_pipeline` | 84.6 | 41.2 | 8.5 | 10.1 |
| `json_codec` | 86.8 | 60.4 | 10.1 | 26.7 |
| `json_stringify` | 86.8 | 52.9 | 8.5 | 16.4 |
| `json_encode` | 85.7 | 52.3 | 8.5 | 15.8 |
| `text_regex` | 77.1 | 34.9 | 6.6 | 6.9 |

## JSON Encode Before / After (Milestone 5)

Pre-optimization baseline captured on `ac3ce096` (both `json_stringify` and `json_encode` using Host `IMP_JSON_STRINGIFY` + `IMP_STR_LEN_CHARS`, and `json_encode` calling `json::stringify(codec::encode(rec))`):

| Case | WasmGC Before (ms) | WasmGC After (ms) | Speedup | Node JS Before (ms) | Node JS After (ms) | JS Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `json_stringify` | 71.566 | **4.628** | **15.46x** | 32.217 | 31.621 | 1.02x |
| `json_encode` (fused `stringify(codec::encode)`) | 70.633 | **2.751** | **25.68x** | 30.850 | **6.502** | **4.74x** |
| `json_encode` (direct `json::encode`) | 70.633 | **2.699** | **26.17x** | 30.850 | **6.505** | **4.74x** |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + hoist (`56e01e1b`) | `json_codec` R1 (`7cc0cde8`) | JSON + DFA (`5a471017`) | M1 (`77f4c4a9`) | M2 (`e1af6de5`) | M3 (`fcf2d930`) | M4: fused `json::decode` | M5: L1+L2 `json::encode` | Total speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | 5.476 | 5.500 | 5.471 | 4.363 | 2.797 | 2.783 | **2.799** | **11.93x** |
| `json_codec` | 153.690 | 116.286 | 56.581 | 4.068 | 4.081 | 3.589 | 3.585 | 2.223 | **2.209** | **69.57x** |
| `text_regex` | 11.012 | 4.994 | 4.983 | 1.266 | 1.142 | 1.097 | 0.821 | 0.815 | **0.804** | **13.70x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 5.047 | 5.076 | 3.796 | 0.552 | 0.559 | **0.538** | **9.46x** |
| `adt_records` | 6.338 | 6.338 | 6.359 | 6.341 | 6.390 | 4.831 | 2.747 | 2.746 | **2.741** | **2.31x** |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 5.444 | 5.498 | 5.013 | 3.163 | 3.158 | **3.127** | **1.74x** |
| `json_stringify` | - | - | - | - | - | - | - | 71.566 | **4.628** | **15.46x** |
| `json_encode` | - | - | - | - | - | - | - | 70.633 | **2.699** | **26.17x** |

## Summary

All 8 workloads now beat Python 3.12 (`1.20x`–`12.52x` faster), and 6 of 8 beat Node 24 V8 JS (with `json_encode` beating Node JS by `2.41x` and Python by `3.24x`). Cold `telora eval` CLI beats cold Python CLI on all 8 workloads (`32.5`–`60.4` ms vs `77.1`–`91.7` ms).
