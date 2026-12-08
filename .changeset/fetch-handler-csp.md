---
"@queuedash/api": minor
---

Serve the dashboard from any framework that speaks Fetch API `Request`s, and keep a strict CSP. The page takes a per-request nonce, and the client and styles can load from your own domain instead of unpkg. `style-src` still needs `'unsafe-inline'`.

API: `createQueuedashFetchHandler` is exported, and `handle(request, { nonce })` puts the nonce on the page's scripts and styles. Every adapter takes `assetBaseUrl`.
