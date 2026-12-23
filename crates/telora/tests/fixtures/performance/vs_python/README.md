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

## Latest Baseline (Milestone 1: zero-alloc interpolation + const bytes globals)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.704 | 5.076 | **1.32x faster** | 1.604 | **4.18x faster** | 5.3 | 10,590,822 |
| `adt_records` | `3849104` | 13.491 | 6.390 | **2.11x faster** | 7.262 | **1.86x faster** | 7.6 | 10,000,600 |
| `checked_ctor` | `5755121` | 11.272 | 5.498 | **2.05x faster** | 11.449 | 1.02x slower | 6.7 | 8,880,553 |
| `collections_pipeline` | `17673216` | 3.737 | 5.471 | 1.46x slower | 4.295 | 1.15x slower | 14.6 | 9,881,354 |
| `json_codec` | `280000` | 6.968 | 4.081 | **1.71x faster** | 34.717 | 4.98x slower | 17.2 | 10,215,983 |
| `text_regex` | `2000` | 0.970 | 1.142 | 1.18x slower | 0.511 | **1.90x faster** | 7.7 | 1,541,065 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 83.5 | 38.4 | 2.0 | 9.0 |
| `adt_records` | 89.6 | 42.8 | 2.0 | 8.0 |
| `checked_ctor` | 87.7 | 39.9 | 1.9 | 8.0 |
| `collections_pipeline` | 79.8 | 52.4 | 9.0 | 10.7 |
| `json_codec` | 85.3 | 63.7 | 10.5 | 26.5 |
| `text_regex` | 79.2 | 37.5 | 6.9 | 7.9 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + interp + hoist (`56e01e1b`) | `json_codec` R1 (`7cc0cde8`) | Pure-WasmGC JSON + DFA (`5a471017`) | Zero-alloc interp + const globals | Total speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | 5.476 | 5.500 | **5.471** | **6.10x** |
| `json_codec` | 153.690 | 116.286 | 56.581 | 4.068 | **4.081** | **37.66x** |
| `text_regex` | 11.012 | 4.994 | 4.983 | 1.266 | **1.142** | **9.64x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 5.047 | 5.076 | 1.00x |
| `adt_records` | 6.338 | 6.338 | 6.359 | 6.341 | 6.390 | 0.99x |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 5.444 | 5.498 | 0.99x |

## Remaining Optimization Targets

1. **`collections_pipeline` (1.46x slower than Python)**: boxed `Int` elements in arrays/tuples/dicts + persistent copying + `consume_fuel`.
2. **`text_regex` (1.29x slower than Python)**: `try_interpolate_fast` per-iteration array allocations + `consume_fuel`.
