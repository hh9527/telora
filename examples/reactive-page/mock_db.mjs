const INITIAL_ORDERS = [
  { id: "o1", status: "active", amount: 120, created_at: 1000 },
  { id: "o2", status: "closed", amount: 300, created_at: 2000 },
  { id: "o3", status: "active", amount: 450, created_at: 3000 },
  { id: "o4", status: "active", amount: 600, created_at: 4000 },
  { id: "o5", status: "active", amount: 220, created_at: 5000 },
  { id: "o6", status: "active", amount: 800, created_at: 6000 },
];

export function createMockDb(rows = INITIAL_ORDERS) {
  const calls = [];

  async function execQuery({ sql, bindings }) {
    calls.push({ sql, bindings: structuredClone(bindings) });

    // Simulate minimal async I/O latency while executing parameterized SQL from model.wasm.
    await Promise.resolve();

    let statusFilter = null;
    let minAmount = null;
    let idx = 0;

    if (sql.includes("status = ?")) {
      statusFilter = bindings[idx++];
    }
    if (sql.includes("amount >= ?")) {
      minAmount = bindings[idx++];
    }

    const filtered = rows
      .filter((r) => {
        if (statusFilter !== null && r.status !== statusFilter) return false;
        if (minAmount !== null && r.amount < minAmount) return false;
        return true;
      })
      .sort((a, b) => a.id.localeCompare(b.id));

    if (sql.startsWith("SELECT COUNT(*) AS total")) {
      return { total: filtered.length };
    }

    let limit = filtered.length;
    let offset = 0;
    if (sql.includes("LIMIT ? OFFSET ?")) {
      limit = bindings[idx++];
      offset = bindings[idx++];
    } else if (sql.includes("LIMIT ?")) {
      limit = bindings[idx++];
    }

    const safeOffset = Math.max(0, offset);
    const safeLimit = Math.max(0, limit);
    return filtered.slice(safeOffset, safeOffset + safeLimit).map((r) => ({
      id: r.id,
      amount: r.amount,
      created_at: r.created_at,
    }));
  }

  return {
    execQuery,
    stats() {
      return {
        calls: calls.length,
        history: calls.map((c) => structuredClone(c)),
      };
    },
    resetStats() {
      calls.length = 0;
    },
  };
}
