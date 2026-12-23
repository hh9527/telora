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

## Latest Baseline (after `collections_pipeline` pure-WasmGC helpers)

Environment: `Intel(R) Xeon(R) Gold 6266C CPU @ 3.00GHz`, `Linux 6.8.0-136-generic x86_64`, `Python 3.12.3`, `Node v24.21.0`.

| Case | Checksum | Python 3.12 (ms) | WasmGC Speed (ms) | vs Python | Node 24 JS (ms) | vs Python | Wasm KB | Fuel |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `scalar_loop` | `5386456` | 6.725 | 5.014 | **1.34x faster** | 1.641 | **4.10x faster** | 5.1 | 10,590,822 |
| `adt_records` | `3849104` | 13.572 | 6.338 | **2.14x faster** | 7.217 | **1.88x faster** | 7.3 | 10,000,600 |
| `checked_ctor` | `5755121` | 11.841 | 5.468 | **2.17x faster** | 11.445 | **1.03x faster** | 6.5 | 8,880,553 |
| `collections_pipeline` | `17673216` | 3.745 | 5.564 | 1.49x slower | 3.945 | 1.05x slower | 14.4 | 9,918,578 |
| `json_codec` | `280000` | 7.180 | 116.286 | 16.20x slower | 33.661 | 4.69x slower | 14.0 | 7,269,983 |
| `text_regex` | `2000` | 0.980 | 4.994 | 5.10x slower | 0.434 | **2.26x faster** | 7.0 | 907,864 |

Cold CLI (median of 3 runs):

| Case | Python CLI cold (ms) | `telora eval` cold (ms) | Frontend (ms) | Wasm Speed compile (ms) |
| --- | ---: | ---: | ---: | ---: |
| `scalar_loop` | 84.1 | 40.1 | 2.0 | 8.4 |
| `adt_records` | 91.5 | 44.3 | 2.1 | 8.6 |
| `checked_ctor` | 89.1 | 41.9 | 1.9 | 7.9 |
| `collections_pipeline` | 79.8 | 53.6 | 8.8 | 11.7 |
| `json_codec` | 84.4 | 189.8 | 10.7 | 36.6 |
| `text_regex` | 76.8 | 40.9 | 6.9 | 7.3 |

## Progress History (WasmGC Speed ms)

| Case | Initial (`3169d682`) | Pure-WasmGC helpers + interp + hoist | Speedup |
| --- | ---: | ---: | ---: |
| `collections_pipeline` | 33.385 | **5.564** | **6.00x** |
| `text_regex` | 11.012 | **4.994** | **2.20x** |
| `json_codec` | 153.690 | **116.286** | **1.32x** |
| `scalar_loop` | 5.090 | 5.014 | 1.02x |
| `adt_records` | 6.338 | 6.338 | 1.00x |
| `checked_ctor` | 5.453 | 5.468 | 1.00x |

## Remaining Optimization Targets

1. **`json_codec` (16.20x slower than Python)**: full provenance `Value` tree materialization + Host ABI round-trips per decode.
2. **`text_regex` (5.10x slower than Python)**: Host ABI crossing + UTF-8 copy on every `regex::is_match` call.
3. **`collections_pipeline` (1.49x slower than Python)**: boxed `Int` elements in arrays/tuples/dicts + persistent copying + `consume_fuel`.
