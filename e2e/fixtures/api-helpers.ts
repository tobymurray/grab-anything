import * as path from "path";
import * as fs from "fs";

function getState() {
  const stateFile = path.join(__dirname, "../.e2e-state.json");
  return JSON.parse(fs.readFileSync(stateFile, "utf8"));
}

export function backendUrl(endpoint: string): string {
  const { backendPort } = getState();
  return `http://localhost:${backendPort}/api/${endpoint.replace(/^\//, "")}`;
}

export async function createListWithToken(
  name: string
): Promise<{ listId: string; token: string }> {
  const { v4: uuidv4 } = await import("uuid");
  const listId = uuidv4();

  // Create list (unauthenticated)
  const listRes = await fetch(backendUrl("lists"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id: listId, name, position: "a0", is_default: false }),
  });
  if (!listRes.ok) throw new Error(`createList failed: ${listRes.status}`);

  // Bootstrap first token (no auth needed for first token per list)
  const tokenRes = await fetch(backendUrl(`tokens/${listId}`), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ permission: "Write" }),
  });
  if (!tokenRes.ok) throw new Error(`createToken failed: ${tokenRes.status}`);
  const { token } = await tokenRes.json();

  return { listId, token };
}

export async function getItems(token: string): Promise<unknown[]> {
  const res = await fetch(backendUrl("items"), {
    headers: { Authorization: `Bearer ${token}` },
  });
  if (!res.ok) throw new Error(`getItems failed: ${res.status}`);
  return res.json();
}
