import { mkdtemp, writeFile, rm, realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { PluginMedia } from "./pluginMedia";

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0))
    await rm(root, { recursive: true, force: true });
});
describe("plugin media streaming", () => {
  async function fixture() {
    const root = await mkdtemp(join(tmpdir(), "daily-media-"));
    roots.push(root);
    let path = join(root, "clip.mp4");
    await writeFile(path, "0123456789");
    path = await realpath(path);
    const server = new PluginMedia();
    let enabled = true;
    const url = server.url("workspace", "plugin:clip", async () => {
      if (!enabled) throw new Error("disabled");
      return { path, mime: "video/mp4" };
    });
    return {
      server,
      url,
      disable: () => {
        enabled = false;
      },
    };
  }
  it("serves bounded seek ranges and supports HEAD and suffix ranges", async () => {
    const { server, url } = await fixture();
    const response = await server.respond(
      new Request(url, { headers: { range: "bytes=2-5" } }),
    );
    expect(response.status).toBe(206);
    expect(response.headers.get("content-range")).toBe("bytes 2-5/10");
    expect(await response.text()).toBe("2345");
    const suffix = await server.respond(
      new Request(url, { headers: { range: "bytes=-3" } }),
    );
    expect(await suffix.text()).toBe("789");
    const head = await server.respond(new Request(url, { method: "HEAD" }));
    expect(head.headers.get("content-length")).toBe("10");
    expect(await head.text()).toBe("");
    const invalid = await server.respond(
      new Request(url, { headers: { range: "bytes=10-99" } }),
    );
    expect(invalid.status).toBe(416);
    const zero = await server.respond(
      new Request(url, { headers: { range: "bytes=-0" } }),
    );
    expect(zero.status).toBe(416);
  });
  it("rechecks plugin availability on each request and revokes closed workspace URLs", async () => {
    const { server, url, disable } = await fixture();
    expect(await (await server.respond(new Request(url))).text()).toBe(
      "0123456789",
    );
    disable();
    expect((await server.respond(new Request(url))).status).toBe(404);
    server.revoke("workspace");
    expect((await server.respond(new Request(url))).status).toBe(404);
  });
  it("does not resolve guessed filesystem URLs", async () => {
    const { server } = await fixture();
    expect(
      (await server.respond(new Request("daily-media://local/etc/passwd")))
        .status,
    ).toBe(404);
  });
});
