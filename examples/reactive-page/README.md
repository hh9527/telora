# Reactive Page with Lazy Content-Addressed Early Cutoff

Demonstrates the simplified reactive model:

- `model.wasm` validates queries at compile time and compiles them at runtime to pure `{ sql, bindings }`.
- `plan.telora` compiles to `plan.mjs` exporting `m = { context, ui, data, assets, answer }` plus `decode_*` validators.
- Node 24 host executes `{ sql, bindings } -> sha256 digest -> execQuery (only on digest miss) -> render -> render_digest`.

## Run Locally

```bash
mkdir -p "${TMPDIR:-.telora-out}"
cargo run -p telora -- -C examples/reactive-page/model_foo build --sdk model_foo -o "${TMPDIR:-.telora-out}/reactive-model.wasm"
TELORA_BIN=./target/debug/telora node examples/reactive-page/server.mjs "${TMPDIR:-.telora-out}/reactive-model.wasm" examples/reactive-page/plan.telora
```
