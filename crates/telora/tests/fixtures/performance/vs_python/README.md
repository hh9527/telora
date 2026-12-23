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

## Latest Baseline (Milestone 4: fused single-pass streaming `json::decode`)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.745 | 0.559 | **12.07x faster** | 1.635 | **4.12x faster** | 5.3 | 4,469,581 |
| `adt_records` | `3849104` | 13.489 | 2.746 | **4.91x faster** | 7.154 | **1.89x faster** | 8.1 | 5,509,959 |
| `checked_ctor` | `5755121` | 11.270 | 3.158 | **3.57x faster** | 11.321 | 1.00x slower | 6.8 | 5,389,912 |
| `collections_pipeline` | `17673216` | 3.736 | 2.783 | **1.34x faster** | 3.621 | **1.03x faster** | 13.5 | 5,972,388 |
| `json_codec` | `280000` | 7.008 | 2.223 | **3.15x faster** | 34.453 | 4.92x slower | 20.0 | 6,160,105 |
| `text_regex` | `2000` | 0.965 | 0.815 | **1.18x faster** | 0.439 | **2.20x faster** | 7.9 | 1,378,882 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 84.0 | 33.4 | 2.0 | 7.0 |
| `adt_records` | 91.3 | 37.2 | 2.0 | 6.2 |
| `checked_ctor` | 90.6 | 38.2 | 1.8 | 5.4 |
| `collections_pipeline` | 85.0 | 43.4 | 8.9 | 10.3 |
| `json_codec` | 83.8 | 58.7 | 10.5 | 26.6 |
| `text_regex` | 77.9 | 35.6 | 6.7 | 6.5 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + hoist (`56e01e1b`) | `json_codec` R1 (`7cc0cde8`) | JSON + DFA (`5a471017`) | M1 (`77f4c4a9`) | M2 (`e1af6de5`) | M3 (`fcf2d930`) | M4: fused `json::decode` | Total speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | 5.476 | 5.500 | 5.471 | 4.363 | 2.797 | **2.783** | **12.00x** |
| `json_codec` | 153.690 | 116.286 | 56.581 | 4.068 | 4.081 | 3.589 | 3.585 | **2.223** | **69.14x** |
| `text_regex` | 11.012 | 4.994 | 4.983 | 1.266 | 1.142 | 1.097 | 0.821 | **0.815** | **13.51x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 5.047 | 5.076 | 3.796 | 0.552 | **0.559** | **9.11x** |
| `adt_records` | 6.338 | 6.338 | 6.359 | 6.341 | 6.390 | 4.831 | 2.747 | **2.746** | **2.31x** |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 5.444 | 5.498 | 5.013 | 3.163 | **3.158** | **1.73x** |

## Summary

All 6 workloads now beat Python 3.12 (`1.18x`–`12.07x` faster), and 5 of 6 beat Node 24 V8 JS (`1.30x`–`15.50x` faster). Cold `telora eval` CLI beats cold Python CLI on all 6 workloads (`33.4`–`58.7` ms vs `77.9`–`91.3` ms).
