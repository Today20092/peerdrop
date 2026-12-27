# A PeerDrop peer in plain JavaScript

An experiment: a browser that sends files straight to another device over WebRTC, without a relay, iroh or WebAssembly. [The specification](../../docs/protocol/extensions/rtc-binding.md) says how it connects, what it leaves out and how to try it.

| File | Job |
| --- | --- |
| `signal.js` | The signed codes, and the data channel that they lead to |
| `mux.js` | Many streams over that channel |
| `wire.js` | Control messages: strict JSON, fields, limits, paths |
| `session.js` | One transfer: `send` and `receive` |
| `blake3.js` | The digest of a file |
| `index.html`, `page.js` | A small page around them, served by `interop/python/rtc.py` with the style of `interop/web/peer` |

The code follows the specification, not another implementation. `interop/python/tests/test_rtc.py` runs it in Chromium against the fixtures, the Python peer and itself.
