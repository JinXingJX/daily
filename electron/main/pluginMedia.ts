import { randomUUID } from "node:crypto";
import { open, realpath } from "node:fs/promises";
import { Readable } from "node:stream";

type Source = { path: string; mime: string };

/** Opaque URLs hold no file paths. Every request revalidates the reference in Rust. */
export class PluginMedia {
  private readonly entries = new Map<
    string,
    { owner: string; key: string; source: () => Promise<Source> }
  >();

  url(owner: string, key: string, source: () => Promise<Source>): string {
    const existing = [...this.entries].find(
      ([, entry]) => entry.owner === owner && entry.key === key,
    );
    if (existing) return `daily-media://local/${existing[0]}`;
    const token = randomUUID();
    this.entries.set(token, { owner, key, source });
    return `daily-media://local/${token}`;
  }

  revoke(owner: string): void {
    for (const [token, entry] of this.entries)
      if (entry.owner === owner) this.entries.delete(token);
  }

  async respond(request: Request): Promise<Response> {
    if (!["GET", "HEAD"].includes(request.method))
      return new Response(null, { status: 405 });
    const url = new URL(request.url);
    const entry =
      url.protocol === "daily-media:" && url.hostname === "local"
        ? this.entries.get(url.pathname.slice(1))
        : undefined;
    if (!entry) return new Response(null, { status: 404 });
    try {
      const source = await entry.source();
      // Reject a reference redirected through a symlink since the Rust validation.
      if ((await realpath(source.path)) !== source.path)
        return new Response(null, { status: 404 });
      return await mediaResponse(request, source);
    } catch {
      return new Response(null, { status: 404 });
    }
  }
}

export async function mediaResponse(
  request: Request,
  source: Source,
): Promise<Response> {
  const file = await open(source.path, "r");
  try {
    const info = await file.stat();
    if (!info.isFile()) {
      await file.close();
      return new Response(null, { status: 404 });
    }
    const headers: Record<string, string> = {
      "content-type": source.mime,
      "accept-ranges": "bytes",
      "access-control-allow-origin": "*",
      "cross-origin-resource-policy": "cross-origin",
      "cache-control": "no-store",
      "x-content-type-options": "nosniff",
    };
    const range = request.headers.get("range");
    let start = 0;
    let end = info.size - 1;
    if (range) {
      const match = /^bytes=(\d*)-(\d*)$/.exec(range);
      if (!match || (!match[1] && !match[2])) {
        await file.close();
        return new Response(null, {
          status: 416,
          headers: { ...headers, "content-range": `bytes */${info.size}` },
        });
      }
      if (!match[1]) start = Math.max(0, info.size - Number(match[2]));
      else {
        start = Number(match[1]);
        if (match[2]) end = Math.min(end, Number(match[2]));
      }
      if (
        !Number.isSafeInteger(start) ||
        !Number.isSafeInteger(end) ||
        start < 0 ||
        start > end ||
        start >= info.size
      ) {
        await file.close();
        return new Response(null, {
          status: 416,
          headers: { ...headers, "content-range": `bytes */${info.size}` },
        });
      }
      headers["content-range"] = `bytes ${start}-${end}/${info.size}`;
    }
    headers["content-length"] = String(Math.max(0, end - start + 1));
    if (request.method === "HEAD" || info.size === 0) {
      await file.close();
      return new Response(null, { status: range ? 206 : 200, headers });
    }
    const stream = file.createReadStream({ start, end, autoClose: true });
    return new Response(Readable.toWeb(stream) as ReadableStream<Uint8Array>, {
      status: range ? 206 : 200,
      headers,
    });
  } catch (error) {
    await file.close();
    throw error;
  }
}
