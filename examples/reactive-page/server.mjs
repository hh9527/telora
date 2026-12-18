import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createWasmModelHost } from "../plan-js/wasm_model_host.mjs";
import { createMockDb } from "./mock_db.mjs";
import { createPageSession } from "./runtime.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const INDEX_HTML = fs.readFileSync(path.join(HERE, "index.html"), "utf8");

export function createApp({
  sdkPath,
  teloraBin = process.env.TELORA_BIN || "telora",
  tempDir,
}) {
  const ownedTmp = !tempDir;
  const workDir = tempDir || fs.mkdtempSync(path.join(os.tmpdir(), "telora-reactive-"));
  const wasmModel = createWasmModelHost({ teloraBin, sdkPath });
  const db = createMockDb();
  const pages = new Map();
  let seq = 0;

  async function handleRequest(method, urlPath, body = null) {
    if (method === "POST" && urlPath === "/api/plans/submit") {
      const source = body && typeof body.source === "string" ? body.source : "";
      const sourceName = (body && body.name) || "plan.telora";
      if (!source.trim()) {
        return { status: 400, headers: { "content-type": "application/json" }, body: { ok: false, error: "empty plan source" } };
      }
      let compiled;
      try {
        compiled = wasmModel.compileJs(source, { sourceMap: "inline", sourceName });
      } catch (err) {
        return {
          status: 400,
          headers: { "content-type": "application/json" },
          body: { ok: false, error: String(err && err.message || err) },
        };
      }

      seq += 1;
      const planId = `p${seq}_${crypto.randomUUID().slice(0, 6)}`;
      const mjsPath = path.join(workDir, `${planId}.mjs`);
      fs.writeFileSync(mjsPath, compiled.source, "utf8");
      const imported = await import(pathToFileURL(mjsPath).href);
      const planMod = imported.createModule({ wasmModel });
      const session = createPageSession(planMod, { execQuery: db.execQuery });

      try {
        const initial = await session.evaluate();
        pages.set(planId, session);
        return {
          status: 200,
          headers: { "content-type": "application/json" },
          body: {
            ok: true,
            planId,
            url: `/pages/${planId}`,
            initial,
            dbCalls: db.stats().calls,
          },
        };
      } catch (err) {
        return {
          status: err.status || 500,
          headers: { "content-type": "application/json" },
          body: { ok: false, error: String(err && err.message || err) },
        };
      }
    }

    if (method === "GET" && (urlPath === "/" || urlPath.startsWith("/pages/"))) {
      return {
        status: 200,
        headers: { "content-type": "text/html; charset=utf-8" },
        body: INDEX_HTML,
      };
    }

    const evalMatch = /^\/api\/pages\/([^/]+)\/eval$/.exec(urlPath);
    if (method === "POST" && evalMatch) {
      const session = pages.get(evalMatch[1]);
      if (!session) {
        return {
          status: 404,
          headers: { "content-type": "application/json" },
          body: { ok: false, error: "unknown page id" },
        };
      }
      try {
        const result = await session.evaluate(body || {});
        return {
          status: 200,
          headers: { "content-type": "application/json" },
          body: {
            ok: true,
            ...result,
            dbCalls: db.stats().calls,
          },
        };
      } catch (err) {
        return {
          status: err.status || 500,
          headers: { "content-type": "application/json" },
          body: { ok: false, error: String(err && err.message || err) },
        };
      }
    }

    return {
      status: 404,
      headers: { "content-type": "application/json" },
      body: { ok: false, error: `not found: ${method} ${urlPath}` },
    };
  }

  function close() {
    wasmModel.close();
    if (ownedTmp) {
      fs.rmSync(workDir, { recursive: true, force: true });
    }
  }

  return { handleRequest, close, db, wasmModel };
}

async function main() {
  const sdkPath = path.resolve(process.argv[2] || path.join(HERE, "model.wasm"));
  const initialPlanPath = path.resolve(process.argv[3] || path.join(HERE, "plan.telora"));
  const app = createApp({ sdkPath });

  let initialUrl = "/";
  if (fs.existsSync(initialPlanPath)) {
    const source = fs.readFileSync(initialPlanPath, "utf8");
    const res = await app.handleRequest("POST", "/api/plans/submit", {
      source,
      name: path.basename(initialPlanPath),
    });
    if (!res.body.ok) {
      console.error("Failed to submit initial plan:", res.body.error);
      app.close();
      process.exit(1);
    }
    initialUrl = res.body.url;
  }

  const port = Number(process.env.PORT || 3000);
  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const raw = Buffer.concat(chunks).toString("utf8");
    const body = raw.trim() ? JSON.parse(raw) : null;
    const urlPath = (req.url || "/").split("?")[0];
    const out = await app.handleRequest(req.method || "GET", urlPath, body);
    res.writeHead(out.status, out.headers);
    res.end(typeof out.body === "string" ? out.body : JSON.stringify(out.body));
  });

  server.listen(port, "127.0.0.1", () => {
    console.log(`Reactive Telora page running at http://127.0.0.1:${port}${initialUrl}`);
  });
  process.on("SIGINT", () => {
    app.close();
    server.close(() => process.exit(0));
  });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
