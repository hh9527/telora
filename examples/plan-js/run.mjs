import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createWasmModelHost } from "./wasm_model_host.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const sdkPath = path.resolve(process.argv[2] || path.join(here, "model.wasm"));
const planJsPath = path.resolve(process.argv[3] || path.join(here, "plan.mjs"));

const wasmModel = createWasmModelHost({ sdkPath });

try {
  const planMod = await import(pathToFileURL(planJsPath).href);
  const plan = planMod.createModule({ wasmModel });

  // 1) Pre-compiled `plan.mjs` calling into `model.wasm`
  const page1 = plan.init(100, 2);
  const page2 = plan.paginate(100, 2, 2);

  // 2) Optional: hot-compile an ad-hoc plan in memory sharing the EXACT same `wasmModel`
  const hotBundle = wasmModel.compileJs(`
use std::array as array;
use model_foo::{ Table, from_dataset, filter_dim, filter_min_amount, project, execute };

pub def high_value_ids: Fn(Int) -> Array(String) = fn(min_amount) {
    let Table(rows) = from_dataset("orders")
        |> filter_dim\\(_, "status", "active")
        |> filter_min_amount\\(_, min_amount)
        |> project\\(_, ["id"])
        |> execute\\(_);
    array::map(rows, fn(r) { r.id })
};
`);
  const hotUrl =
    "data:text/javascript;base64," + Buffer.from(hotBundle.source, "utf8").toString("base64");
  const hotMod = await import(hotUrl);
  const hotPlan = hotMod.createModule({ wasmModel });

  console.log(
    JSON.stringify(
      {
        sdk: wasmModel.info(),
        page1,
        page2,
        hotHighValueIds: hotPlan.high_value_ids(400),
      },
      null,
      2,
    ),
  );
} finally {
  wasmModel.close();
}
