# `plan.telora -> plan.mjs` with `model.wasm`

Hand-written `plan.telora` compiled against a self-contained `model.wasm` (`onto_meta -> onto -> model_foo`) and executed in Node 24 sharing a single in-memory `wasmModel` host.

## 1. Build `model.wasm` (once per model change)

From the repository root:

```bash
mkdir -p "${TMPDIR:-.telora-out}"
cargo run -p telora -- -C examples/plan-js/model_foo build --sdk model_foo -o "${TMPDIR:-.telora-out}/model.wasm"
```

## 2. Compile `plan.telora -> plan.mjs` (uses `model.wasm` as Stage 0 compiler plugin)

```bash
cargo run -p telora -- compile-js --sdk "${TMPDIR:-.telora-out}/model.wasm" examples/plan-js/plan.telora -o "${TMPDIR:-.telora-out}/plan.mjs"
```

Try breaking `"active"` in `examples/plan-js/plan.telora` (e.g. `"unknown"`) — `compile-js` catches it at compile time via `model.wasm`'s Stage 0 plugin before emitting JS.

## 3. Execute `plan.mjs` in Node 24 (calls `model.wasm` via `ctx.wasmModel`)

```bash
TELORA_BIN=./target/debug/telora node examples/plan-js/run.mjs "${TMPDIR:-.telora-out}/model.wasm" "${TMPDIR:-.telora-out}/plan.mjs"
```
