import { describe, expect, test } from "vitest";

import { version } from "../../package.json";
import * as api from "../main";
import {
  createQueuedashFetchHandler,
  createQueuedashHtml,
} from "../server-adapters/utils";

const scriptAndStyleTags = (html: string) =>
  html.match(/<(script|style|link\s+data-queuedash-styles)\b[^>]*>/g) ?? [];

describe("createQueuedashHtml", () => {
  test("includes server-provided UI configuration in the bootstrap", () => {
    const html = createQueuedashHtml("/admin/queuedash", {
      instanceId: "operations",
      branding: {
        name: "Acme Queues",
        logoUrl: "/assets/acme.svg",
        logoAlt: "Acme",
      },
      defaults: {
        theme: "dark",
      },
    });

    expect(html).toContain("<title>Acme Queues</title>");
    expect(html).toContain('"apiUrl":"/admin/queuedash/trpc"');
    expect(html).toContain('"instanceId":"operations"');
    expect(html).toContain('"logoUrl":"/assets/acme.svg"');
    expect(html).toContain('"theme":"dark"');
  });

  test("escapes branding and bootstrap values before embedding them", () => {
    const html = createQueuedashHtml("</script><script>alert(1)</script>", {
      branding: {
        name: "</title><script>alert(1)</script>",
        faviconUrl: '"><script>alert(1)</script>',
      },
    });

    expect(html).toContain(
      "<title>&lt;/title&gt;&lt;script&gt;alert(1)&lt;/script&gt;</title>",
    );
    expect(html).toContain(
      'href="&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;"',
    );
    expect(html).toContain("\\u003c/script\\u003e");
    expect(html).not.toContain(
      'window.__INITIAL_STATE__ = {"apiUrl":"</script>',
    );
  });

  test("uses Queuedash when no custom product name is configured", () => {
    const html = createQueuedashHtml("/queuedash");
    expect(html).toContain("<title>Queuedash</title>");
  });

  test("links the inline Queuedash favicon by default", () => {
    const html = createQueuedashHtml("/queuedash");
    expect(html).toMatch(
      /<link\s+rel="icon"\s+href="data:image\/svg\+xml,[^"]+"\s*\/>/,
    );
  });

  test("prefers a custom favicon from branding", () => {
    const html = createQueuedashHtml("/queuedash", {
      branding: { faviconUrl: "/assets/acme-favicon.svg" },
    });
    expect(html).toMatch(
      /<link\s+rel="icon"\s+href="\/assets\/acme-favicon.svg"\s*\/>/,
    );
    expect(html).not.toContain("data:image/svg+xml");
  });

  test("loads the client and styles from unpkg without a nonce by default", () => {
    const html = createQueuedashHtml("/queuedash");
    expect(html).toContain(
      `href="https://unpkg.com/@queuedash/ui@${version}/dist/styles.css"`,
    );
    expect(html).toContain(
      `src="https://unpkg.com/@queuedash/client@${version}/dist/main.mjs"`,
    );
    expect(html).not.toContain("nonce");
  });

  test("puts the nonce on every script and style tag", () => {
    const tags = scriptAndStyleTags(
      createQueuedashHtml("/queuedash", undefined, undefined, {
        nonce: "abc123",
      }),
    );

    expect(tags).toHaveLength(4);
    for (const tag of tags) expect(tag).toContain('nonce="abc123"');
  });

  test("loads the client and styles from the asset base URL", () => {
    const html = createQueuedashHtml("/queuedash", undefined, undefined, {
      assetBaseUrl: "/assets/",
    });
    expect(html).toContain(
      `href="/assets/@queuedash/ui@${version}/dist/styles.css"`,
    );
    expect(html).toContain(
      `src="/assets/@queuedash/client@${version}/dist/main.mjs"`,
    );
    expect(html).not.toContain("unpkg.com");
  });

  test("escapes the nonce and asset base URL", () => {
    const html = createQueuedashHtml("/queuedash", undefined, undefined, {
      assetBaseUrl: '"><script>alert(1)</script>',
      nonce: '"><script>alert(1)</script>',
    });
    expect(scriptAndStyleTags(html)).toHaveLength(4);
    expect(html).not.toContain('"><script>alert(1)');
    expect(html).toContain('nonce="&quot;&gt;&lt;script&gt;');
  });
});

describe("createQueuedashFetchHandler", () => {
  const request = (path: string) => new Request(`http://localhost${path}`);

  test("serves only paths beneath the base URL", async () => {
    const handle = createQueuedashFetchHandler({
      baseUrl: "/queuedash",
      ctx: { queues: [] },
    });

    for (const path of ["/queuedash", "/queuedash/", "/queuedash/settings"]) {
      expect((await handle(request(path))).status).toBe(200);
    }
    for (const path of ["/queuedashboard", "/other/queuedash/settings"]) {
      expect((await handle(request(path))).status).toBe(404);
    }
  });

  test("accepts a base URL with a trailing slash", async () => {
    const handle = createQueuedashFetchHandler({
      baseUrl: "/queuedash/",
      ctx: { queues: [] },
    });

    expect((await handle(request("/queuedash/settings"))).status).toBe(200);
    expect((await handle(request("/queuedash/auth/session"))).status).toBe(404);
  });

  test("is exported from the package entry", () => {
    expect(api.createQueuedashFetchHandler).toBe(createQueuedashFetchHandler);
  });

  test("serves the page with the asset base URL and each request's nonce", async () => {
    const handle = createQueuedashFetchHandler({
      baseUrl: "/queuedash",
      ctx: { queues: [] },
      assetBaseUrl: "/assets",
    });

    const first = await (
      await handle(request("/queuedash"), { nonce: "first" })
    ).text();
    const second = await (
      await handle(request("/queuedash"), { nonce: "second" })
    ).text();

    expect(first).toContain(
      `src="/assets/@queuedash/client@${version}/dist/main.mjs" nonce="first"`,
    );
    expect(second).toContain('nonce="second"');
    expect(second).not.toContain('nonce="first"');
  });
});
