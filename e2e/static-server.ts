import * as fs from "fs";
import * as http from "http";
import * as path from "path";

const TYPES: Record<string, string> = {
  ".css": "text/css",
  ".html": "text/html",
  ".js": "text/javascript",
  ".json": "application/json",
  ".png": "image/png",
  ".wasm": "application/wasm",
};

/** Serves a Trunk `dist` directory as `trunk serve` does: a path with no file gets index.html. */
export async function serveDist(dist: string, port: number): Promise<void> {
  const files = new Map<string, { body: Buffer; type: string; modified: string }>();
  for (const entry of fs.readdirSync(dist, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const file = path.join(entry.parentPath, entry.name);
    files.set("/" + path.relative(dist, file), {
      body: fs.readFileSync(file),
      type: TYPES[path.extname(file)] ?? "application/octet-stream",
      modified: fs.statSync(file).mtime.toUTCString(),
    });
  }
  const index = files.get("/index.html");
  if (!index) throw new Error(`${dist} has no index.html: build the frontend first`);

  const server = http.createServer((req, res) => {
    const { body, type, modified } = files.get(new URL(req.url!, "http://localhost").pathname) ?? index;
    res.writeHead(200, { "Content-Type": type, "Content-Length": body.length, "Last-Modified": modified });
    res.end(req.method === "HEAD" ? undefined : body);
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, resolve);
  });
  server.unref();
}
