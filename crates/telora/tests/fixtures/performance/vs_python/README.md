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

## Latest Baseline (after `json_codec` fast-path + inline decode)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.725 | 5.026 | **1.34x faster** | 1.608 | **4.18x faster** | 5.2 | 10,590,822 |
| `adt_records` | `3849104` | 13.553 | 6.359 | **2.13x faster** | 7.161 | **1.89x faster** | 7.4 | 10,000,600 |
| `checked_ctor` | `5755121` | 11.255 | 5.481 | **2.05x faster** | 11.320 | 1.01x slower | 6.5 | 8,880,553 |
| `collections_pipeline` | `17673216` | 3.881 | 5.476 | 1.41x slower | 3.622 | **1.07x faster** | 14.5 | 9,918,578 |
| `json_codec` | `280000` | 7.141 | 56.581 | 7.92x slower | 34.289 | 4.80x slower | 15.1 | 4,285,983 |
| `text_regex` | `2000` | 0.948 | 4.983 | 5.26x slower | 0.467 | **2.03x faster** | 7.1 | 907,864 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 84.9 | 40.6 | 2.0 | 8.6 |
| `adt_records` | 91.3 | 43.0 | 2.1 | 8.6 |
| `checked_ctor` | 91.0 | 41.9 | 1.9 | 8.6 |
| `collections_pipeline` | 80.8 | 55.0 | 9.0 | 13.6 |
| `json_codec` | 83.9 | 134.8 | 10.4 | 40.0 |
| `text_regex` | 78.7 | 41.9 | 8.8 | 8.1 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Helpers + interp + hoist (`56e01e1b`) | `json_codec` fast-path + inline decode | Total speedup |
| --- | ---: | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | 5.564 | **5.476** | **6.10x** |
| `json_codec` | 153.690 | 116.286 | **56.581** | **2.72x** |
| `text_regex` | 11.012 | 4.994 | **4.983** | **2.21x** |
| `scalar_loop` | 5.090 | 5.014 | 5.026 | 1.01x |
| `adt_records` | 6.338 | 6.338 | 6.359 | 1.00x |
| `checked_ctor` | 5.453 | 5.468 | 5.481 | 1.00x |

## Remaining Optimization Targets

1. **`json_codec` (7.92x slower than Python)**: host `StructRef::new`/`ArrayRef::new_fixed` overhead building intermediate `Value` tree per decode.
2. **`text_regex` (5.26x slower than Python)**: Host ABI crossing + byte-array iteration per `regex::is_match` call.
3. **`collections_pipeline` (1.41x slower than Python)**: boxed `Int` elements in arrays/tuples/dicts + persistent copying + `consume_fuel`.
