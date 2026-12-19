# Bookmarkable local web authentication (macOS)

`panda --home "$home" web --hosted` is the GUI LaunchAgent's foreground command. Its only listener is `127.0.0.1:17451`. Bookmark **http://127.0.0.1:17451/** (not `localhost`) while the genuine service is running. The command neither opens a browser nor prints a credential. With no flags, `panda web` still uses the original ephemeral port and fragment-token launch link. Use the same Pandaemon home for the LaunchAgent and the device management commands below; the existing `PANDA_SOCKET` override still takes precedence over `--home`.

1. In the browser, click **Get pairing code**. Compare the browser's code with the native dialog opened by **Show macOS approval**.
2. Click **Approve** in the macOS dialog only if you initiated this request from the exact bookmark and both codes match. Otherwise choose **Deny** (also the default). Do not paste a URL, token, or code anywhere. Pairing needs a logged-in GUI session, WebCrypto, and key storage in IndexedDB. If macOS cannot show a dialog, enrollment fails closed.
3. A remembered browser profile can prove possession again without a dialog, including after a service restart. A different browser profile or cleared site storage needs an explicit new approval. No failed board write is automatically retried; check current state before submitting again.

```sh
panda --home "$home" web --list-devices
panda --home "$home" web --revoke-device DEVICE_ID
```

These commands do not use the web listener. Revocation invalidates the device and its existing bearer sessions on the next authorization check, without finding or restarting the service. It does not cancel a request already authorized or recall data already seen. A revoked browser can pair again only through explicit native approval. Re-enrollment creates a new enrollment generation; its old sessions remain invalid. Device IDs are fingerprints, not credentials.

## Boundary and limits

- Static shell assets can be fetched unauthenticated. Everything under `/api` other than the two exact authentication POST paths requires an `Authorization: Bearer …` credential before dispatch. Host must be exactly `127.0.0.1:17451`; a supplied Origin must be exactly `http://127.0.0.1:17451`. Auth and other writes require that Origin and JSON. Same-origin GETs can omit Origin. No CORS, cookies, query tokens, or peer-trust authorization.
- A remembered browser uses a nonextractable WebCrypto P-256 key in IndexedDB; the service stores only allowed public keys and enrollment generations in a private per-home directory (0700) and file (0600). CLI and service writes are serialized and replace the file atomically. Each session is minted only after ring verifies a fresh, single-use ECDSA P-256/SHA-256 proof. A new device additionally requires the native, code-matched approval, which is tied to that proof. No session bearer is persisted by the service; in the browser it lives in tab sessionStorage (or memory). No credentials in hosted URLs, cookies, or service log output.
- Up to 16 devices, 16 outstanding proofs (120 seconds each), and 64 in-memory sessions (up to eight hours, lost on restart and older sessions rotate out at capacity). Auth request bodies are capped at 1 KiB. At most one approval dialog at a time (45 seconds, with an outer process timeout and five-second cooldown). A local process can spoof HTTP headers and attempt to exhaust slots or trigger its own dialog, but cannot prove a remembered key or gain enrollment without an explicit approval. Deny unsolicited dialogs.
- This is not a same-user malware boundary. A compromised browser profile, executable, or home is outside the guarantee. HTTP on a fixed loopback origin does not let the browser verify which executable owns the port: a different local process serving that same address while Pandaemon is stopped could serve hostile same-origin code. Nonextractability prevents exporting the private key, not misuse by such code executing in its origin. Use the bookmark only while the installed service is running. Do not expose or reverse-proxy this listener.
