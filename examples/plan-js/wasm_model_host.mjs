import { Worker, MessageChannel, receiveMessageOnPort } from "node:worker_threads";

const WORKER_SCRIPT = `
import { parentPort, workerData } from "node:worker_threads";
import { spawn } from "node:child_process";
import readline from "node:readline";

const child = spawn(workerData.teloraBin, ["sdk-host", "--sdk", workerData.sdkPath], {
  stdio: ["pipe", "pipe", "pipe"],
});

const pending = [];
let stderrTail = "";
let closedReason = null;

function replySync(item, payload) {
  item.port.postMessage(payload);
  item.port.close();
  Atomics.store(item.signal, 0, 1);
  Atomics.notify(item.signal, 0, 1);
}

function failAll(reason) {
  if (!closedReason) closedReason = reason;
  while (pending.length > 0) {
    const item = pending.shift();
    replySync(item, { ok: false, error: reason });
  }
}

child.stderr.on("data", (chunk) => {
  stderrTail = (stderrTail + chunk.toString("utf8")).slice(-4096);
});

child.on("error", (err) => {
  failAll("telora sdk-host spawn error: " + (err && err.message || String(err)));
});

child.on("exit", (code, sig) => {
  const detail = stderrTail.trim();
  const msg = "telora sdk-host exited (code=" + code + ", signal=" + sig + ")" + (detail ? ": " + detail : "");
  failAll(msg);
});

const rl = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
rl.on("line", (line) => {
  const item = pending.shift();
  if (!item) return;
  replySync(item, { ok: true, line });
});

parentPort.on("message", (msg) => {
  if (msg.type === "close") {
    closedReason = "sdk host closed";
    try { child.stdin.end(); } catch {}
    try { child.kill(); } catch {}
    replySync(msg, { ok: true });
    process.exit(0);
  }
  if (closedReason) {
    replySync(msg, { ok: false, error: closedReason });
    return;
  }
  pending.push({ signal: msg.signal, port: msg.port });
  child.stdin.write(JSON.stringify(msg.req) + "\\n");
});
`;

export function createWasmModelHost({ teloraBin = process.env.TELORA_BIN || "telora", sdkPath }) {
  if (!sdkPath) {
    throw new Error("createWasmModelHost requires sdkPath");
  }
  const worker = new Worker(WORKER_SCRIPT, {
    eval: true,
    workerData: { teloraBin, sdkPath },
  });
  let isClosed = false;

  function sendSync(type, req) {
    const signal = new Int32Array(new SharedArrayBuffer(4));
    const { port1, port2 } = new MessageChannel();
    worker.postMessage({ type, req, signal, port: port2 }, [port2]);
    Atomics.wait(signal, 0, 0);
    const wrapped = receiveMessageOnPort(port1)?.message;
    port1.close();
    if (!wrapped) {
      throw new Error("sdk host worker returned no response");
    }
    if (!wrapped.ok) {
      throw new Error(wrapped.error || "sdk host error");
    }
    if (type === "close") {
      return null;
    }
    const resp = JSON.parse(wrapped.line);
    if (!resp.ok) {
      throw new Error(resp.error || "sdk call failed");
    }
    return resp.result;
  }

  return {
    info() {
      if (isClosed) throw new Error("wasmModel host is closed");
      return sendSync("req", { op: "info" });
    },
    callOp(name, plan, args) {
      if (isClosed) throw new Error("wasmModel host is closed");
      return sendSync("req", { op: "call_op", name, plan, args });
    },
    compileJs(source, opts = {}) {
      if (isClosed) throw new Error("wasmModel host is closed");
      return sendSync("req", {
        op: "compile_js",
        source,
        exports: opts.exports || [],
        module: opts.module ?? null,
        source_map: opts.sourceMap ?? "none",
        source_name: opts.sourceName ?? null,
      });
    },
    check(source, opts = {}) {
      if (isClosed) throw new Error("wasmModel host is closed");
      return sendSync("req", {
        op: "check",
        source,
        module: opts.module ?? null,
      });
    },
    close() {
      if (isClosed) return;
      isClosed = true;
      sendSync("close", null);
      worker.unref();
    },
  };
}
