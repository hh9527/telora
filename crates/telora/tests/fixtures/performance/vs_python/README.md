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

## Latest Baseline (after pure-WasmGC JSON parser + regex byte-DFA)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.774 | 5.047 | **1.34x faster** | 1.608 | **4.21x faster** | 5.2 | 10,590,822 |
| `adt_records` | `3849104` | 13.543 | 6.341 | **2.14x faster** | 7.109 | **1.91x faster** | 7.4 | 10,000,600 |
| `checked_ctor` | `5755121` | 11.285 | 5.444 | **2.07x faster** | 11.242 | **1.00x faster** | 6.5 | 8,880,553 |
| `collections_pipeline` | `17673216` | 3.758 | 5.500 | 1.46x slower | 3.832 | 1.02x slower | 14.5 | 9,918,578 |
| `json_codec` | `280000` | 7.332 | 4.068 | **1.80x faster** | 34.698 | 4.73x slower | 17.4 | 10,249,983 |
| `text_regex` | `2000` | 0.981 | 1.266 | 1.29x slower | 0.449 | **2.18x faster** | 7.6 | 1,564,877 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 83.5 | 40.2 | 2.0 | 8.1 |
| `adt_records` | 91.8 | 42.8 | 2.0 | 8.7 |
| `checked_ctor` | 88.6 | 41.2 | 1.9 | 8.4 |
| `collections_pipeline` | 81.6 | 54.0 | 9.0 | 10.8 |
| `json_codec` | 84.7 | 81.9 | 10.4 | 42.8 |
| `text_regex` | 78.4 | 37.8 | 6.8 | 7.4 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + interp + hoist (`56e01e1b`) | `json_codec` R1 (`7cc0cde8`) | Pure-WasmGC JSON + regex DFA | Total speedup |
| --- | ---: | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | 5.476 | **5.500** | **6.07x** |
| `json_codec` | 153.690 | 116.286 | 56.581 | **4.068** | **37.78x** |
| `text_regex` | 11.012 | 4.994 | 4.983 | **1.266** | **8.70x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 5.047 | 1.01x |
| `adt_records` | 6.338 | 6.338 | 6.359 | 6.341 | 1.00x |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 5.444 | 1.00x |

## Remaining Optimization Targets

1. **`collections_pipeline` (1.46x slower than Python)**: boxed `Int` elements in arrays/tuples/dicts + persistent copying + `consume_fuel`.
2. **`text_regex` (1.29x slower than Python)**: `try_interpolate_fast` per-iteration array allocations + `consume_fuel`.
