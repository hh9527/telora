import crypto from "node:crypto";

export function canonicalJson(value) {
  if (value === null || typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return "[" + value.map(canonicalJson).join(",") + "]";
  }
  const keys = Object.keys(value).sort();
  return "{" + keys.map((k) => JSON.stringify(k) + ":" + canonicalJson(value[k])).join(",") + "}";
}

export function digestOf(value) {
  return crypto.createHash("sha256").update(canonicalJson(value)).digest("hex").slice(0, 16);
}

export function unwrapTeloraValue(v) {
  if (v === null || typeof v !== "object" || Array.isArray(v) || typeof v.tag !== "string") {
    return v;
  }
  switch (v.tag) {
    case "None":
      return null;
    case "True":
      return true;
    case "False":
      return false;
    case "Int":
    case "Float":
    case "String":
      return v.value;
    case "Bytes":
      return Array.from(v.value);
    case "Array":
      return v.value.map(unwrapTeloraValue);
    case "Object": {
      const out = {};
      for (const k of Object.keys(v.value).sort()) {
        out[k] = unwrapTeloraValue(v.value[k]);
      }
      return out;
    }
    default:
      return v;
  }
}

export class ValidationError extends Error {
  constructor(message) {
    super(message);
    this.status = 400;
  }
}

function decodeWithTelora(decoder, value, label) {
  if (typeof decoder !== "function") return value;
  const res = decoder(JSON.stringify(value));
  if (res && res.tag === "Err") {
    const msg = res.value && res.value.__blame ? res.value.__blame : String(res.value);
    throw new ValidationError(`${label} decode failed: ${msg}`);
  }
  return res && res.tag === "Ok" ? res.value : res;
}

export function createPageSession(planMod, { execQuery }) {
  const m = planMod.m;
  if (!m || !m.context || !m.ui || !m.data || !m.assets || typeof m.answer !== "function") {
    throw new Error("compiled module must export `m = { context, ui, data, assets, answer }`");
  }

  let currentContext = structuredClone(m.context);
  let currentUi = structuredClone(m.ui);

  // input_digest -> { result, input_digest, result_digest }
  const queryCache = new Map();
  // nodeKey -> { depsDigest, trackedDeps, render_result, render_digest }
  const renderCache = new Map();

  async function evaluate(patch = {}) {
    const nextContext =
      patch.context !== undefined
        ? decodeWithTelora(planMod.decode_context, patch.context, "context")
        : currentContext;
    const nextUi =
      patch.ui !== undefined ? decodeWithTelora(planMod.decode_ui, patch.ui, "ui") : currentUi;

    const contextDigest = digestOf(nextContext);
    const uiDigest = digestOf(nextUi);

    // 1. Data stage: pure query construction -> canonical input_digest -> lazy async execQuery
    const dataEntries = {};
    const dataValues = {};
    const dataTrace = {};

    for (const [key, queryFn] of Object.entries(m.data)) {
      const rawQuery = queryFn({ context: nextContext, ui: nextUi });
      const normalized = {
        sql: rawQuery.sql,
        bindings: Array.isArray(rawQuery.bindings)
          ? rawQuery.bindings.map(unwrapTeloraValue)
          : [],
      };
      const input_digest = digestOf(normalized);

      let cached = false;
      let entry = queryCache.get(input_digest);
      if (entry) {
        cached = true;
      } else {
        const rawResult = await execQuery(normalized);
        const decoder = planMod["decode_" + key];
        const decoded = decodeWithTelora(decoder, rawResult, `data.${key}`);
        const result_digest = digestOf(decoded);
        entry = { result: decoded, input_digest, result_digest };
        queryCache.set(input_digest, entry);
      }

      dataEntries[key] = entry;
      dataValues[key] = entry.result;
      dataTrace[key] = {
        sql: normalized.sql,
        bindings: normalized.bindings,
        input_digest: entry.input_digest,
        result_digest: entry.result_digest,
        cached,
      };
    }

    // 2. Render stage (`assets.*` + `answer`): early cutoff via tracked dependency digests
    const assetResults = {};
    const assetTrace = {};

    function computeDepDigest(dep) {
      if (dep === "context") return contextDigest;
      if (dep === "ui") return uiDigest;
      if (dep.startsWith("data.")) {
        const k = dep.slice(5);
        return dataEntries[k] ? dataEntries[k].result_digest : "missing";
      }
      if (dep.startsWith("assets.")) {
        const k = dep.slice(7);
        const a = evalAsset(k);
        return a.render_digest;
      }
      return "unknown";
    }

    function evalRenderNode(nodeKey, fn) {
      const prev = renderCache.get(nodeKey);
      if (prev) {
        const prevPairDigest = digestOf(prev.trackedDeps.map((d) => [d, computeDepDigest(d)]));
        if (prevPairDigest === prev.depsDigest) {
          return {
            render_result: prev.render_result,
            render_digest: prev.render_digest,
            cached: true,
          };
        }
      }

      const deps = new Set();
      const dataProxy = new Proxy(dataValues, {
        get(target, prop) {
          if (typeof prop === "string") deps.add("data." + prop);
          return target[prop];
        },
      });
      const assetsProxy = new Proxy(
        {},
        {
          get(_target, prop) {
            if (typeof prop === "string") {
              deps.add("assets." + prop);
              return evalAsset(prop).render_result;
            }
            return undefined;
          },
        },
      );
      const scopeProxy = new Proxy(
        { context: nextContext, ui: nextUi, data: dataProxy, assets: assetsProxy },
        {
          get(target, prop) {
            if (prop === "context" || prop === "ui") {
              deps.add(prop);
            }
            return target[prop];
          },
        },
      );

      const render_result = fn(scopeProxy);
      const render_digest = digestOf(render_result);
      const trackedDeps = Array.from(deps).sort();
      const depsDigest = digestOf(trackedDeps.map((d) => [d, computeDepDigest(d)]));
      renderCache.set(nodeKey, { depsDigest, trackedDeps, render_result, render_digest });
      return { render_result, render_digest, cached: false };
    }

    function evalAsset(key) {
      if (assetResults[key]) {
        return assetResults[key];
      }
      const fn = m.assets[key];
      if (typeof fn !== "function") {
        throw new Error(`missing asset renderer ${key}`);
      }
      const res = evalRenderNode("assets." + key, fn);
      assetResults[key] = res;
      assetTrace[key] = { render_digest: res.render_digest, cached: res.cached };
      return res;
    }

    for (const key of Object.keys(m.assets)) {
      evalAsset(key);
    }

    const answerRes = evalRenderNode("answer", m.answer);

    currentContext = nextContext;
    currentUi = nextUi;

    const plainAssets = {};
    for (const [k, v] of Object.entries(assetResults)) {
      plainAssets[k] = v.render_result;
    }

    return {
      context: nextContext,
      ui: nextUi,
      assets: plainAssets,
      answer: answerRes.render_result,
      trace: {
        context_digest: contextDigest,
        ui_digest: uiDigest,
        data: dataTrace,
        assets: assetTrace,
        answer: { render_digest: answerRes.render_digest, cached: answerRes.cached },
      },
    };
  }

  return {
    evaluate,
    state() {
      return {
        context: structuredClone(currentContext),
        ui: structuredClone(currentUi),
      };
    },
  };
}
