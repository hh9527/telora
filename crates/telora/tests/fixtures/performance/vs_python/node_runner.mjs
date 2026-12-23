import { pathToFileURL } from "node:url";
import { join } from "node:path";
import { performance } from "node:perf_hooks";

const [, , jsDir, warmupStr, samplesStr, ...cases] = process.argv;
const warmup = Number(warmupStr);
const samples = Number(samplesStr);

function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1
    ? sorted[mid]
    : (sorted[mid - 1] + sorted[mid]) / 2;
}

function unwrapInt(val, name) {
  if (!val || val.tag !== "Int") {
    throw new Error(`${name}: expected Value::Int, got ${JSON.stringify(val)}`);
  }
  return typeof val.value === "bigint" ? Number(val.value) : Number(val.value);
}

for (const name of cases) {
  const url = pathToFileURL(join(jsDir, `${name}.mjs`)).href;
  const mod = await import(url);
  const createModule = mod.createModule ?? mod.default;

  let lastResult = 0;
  for (let i = 0; i < warmup; i++) {
    lastResult = unwrapInt(createModule().result, name);
  }

  const times = [];
  for (let i = 0; i < samples; i++) {
    const t0 = performance.now();
    const res = unwrapInt(createModule().result, name);
    const dt = performance.now() - t0;
    if (warmup > 0 && res !== lastResult) {
      throw new Error(`${name}: non-deterministic JS result ${res} != ${lastResult}`);
    }
    lastResult = res;
    times.push(dt);
  }

  console.log(
    JSON.stringify({
      case: name,
      result: lastResult,
      node_eval_ms: median(times),
    }),
  );
}
