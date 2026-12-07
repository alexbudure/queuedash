---
"@queuedash/api": minor
---

`createQueuedashFetchHandler` is now exported, so frameworks without a built-in adapter can serve the dashboard from a Fetch API `Request`. The dashboard page takes a per-request CSP `nonce`, which goes on its script and style tags, and every adapter takes an `assetBaseUrl` to load the client and styles from somewhere other than unpkg, such as your own domain.
