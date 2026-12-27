# External protocol evidence

[Version 1 targets](bridges/targets.json) are pins for future runs. No adapter or release has
been verified here. Select the external protocol and direction explicitly. Keep identity, grants,
consent and results separate on each leg. Never fall back from a native refusal to a bridge.

| Target and protocol | Both directions to test | Positive external evidence | What remains unknown |
| --- | --- | --- | --- |
| [LocalSend 1.19.1](https://github.com/localsend/localsend/tree/e81861cbb444a423a86262b2731c917ba7ed2eaf), [v2.2 specification](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#4-file-transfer) | App uploads to adapter, adapter uploads to app | HTTPS LAN request accepted for each selected file. Record whether the optional SHA-256 was checked. | A reply alone cannot show an independent byte check or durable publication. Confirm implementation behavior on the pinned app. |
| [sendme 0.37.3](https://github.com/n0-computer/sendme/tree/265c1e3cb77606b35a707fc8de70cd59785ac41f), [iroh-blobs 0.103.1](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/Cargo.toml#L24) | App fetches a collection, adapter fetches a collection | Check the collection and every exported file at the recipient. | Providing a ticket, seeing a connection or serving bytes cannot show final storage at the recipient. |

- **LocalSend.** Follow the [fingerprint rules](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#2-fingerprint).
  HTTPS uses the certificate digest. HTTP uses a generated value and is outside this test profile.
  [Preparation](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L151-L249)
  may omit a checksum. A supplied checksum that disagrees should give 422. Keep an absent
  checksum distinct from a successful comparison. Record session cancellation separately.
  Version 3 diagrams and browser download routes are outside this matrix.
- **sendme.** Even [a single file is a collection](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs#L372-L382).
  The [provider uses the blobs ALPN and HashSeq ticket](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs#L730-L755).
  Test [export](https://github.com/n0-computer/sendme/blob/265c1e3cb77606b35a707fc8de70cd59785ac41f/src/main.rs#L491-L509)
  separately. Sharing iroh with PeerDrop establishes no native session.

[The offline checker](../../../interop/python/tests/test_bridge_results.py) consumes synthetic
observations only. Run `uv run --frozen --project interop/python pytest -q interop/python/tests/test_bridge_results.py`.
A supported pin means the checker understands that observation. It gives no upstream pass.
Keep unsupported versions, cancellation, mismatches and missing acknowledgements visible.
Do not promote any external result to a PeerDrop `saved` receipt or merge it with [pair evidence](pairs.md).

The website shows the progress of each bridge. When a step is finished, raise `done` in
[how-it-works.ts](../../../site/src/data/how-it-works.ts) in the same pull request.
