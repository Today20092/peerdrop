# Optional browser control

This standalone Worker times a 1 MiB download and 1 MiB upload, including
HTTPS and edge processing. It compares SHA-256 in both directions. It never
uses PeerDrop grants, reads device files or saves bodies. The test page
starts only on a button press. Keep results separate from native PeerDrop
transfers. For example, run on Wi-Fi and cellular on the same phone to
isolate connectivity issues before testing PeerDrop.

From this folder, run `node --test worker.test.mjs` with Node 22+.
Use `npx wrangler dev --local` for local Workers runtime checks. The browser
needs a secure context (localhost or HTTPS) for Web Crypto. Public endpoints
and preview URLs are disabled. Before any hosted test, configure a dedicated
hostname behind Cloudflare Access, limit requests, and review logging and
billing. The 1 MiB body limit applies per upload. Do not use this endpoint
as a file relay.
