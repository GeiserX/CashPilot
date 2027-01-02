# Fleet transport: pinned keys, then iroh

Status: design spec, 2026-11-27. It covers steps 2 and 3 of the fleet security plan. Step 1 shipped first, in [#870](https://github.com/GeiserX/CashPilot/pull/870): no box sends its key over plain `http://` to a public host ([the rule](fleet.md#plain-http-only-on-your-own-network)). Step 2 ships in two parts: step 2a below, then step 2b, which is the rest of step 2 on this page. Step 2b ships in 4.1 for the server and the Docker worker, as an option the owner turns on per box (sections 7 and 8, revised 2027-01-01). Where an older section disagrees with sections 7, 8 and 12, those three win.

## Step 2a: what ships first

Step 2a is server authentication only. It is a minor release, and no box is paired again.

- The UI makes its identity key and its TLS leaf (sections 3 and 4) and opens the fleet port, `8443` (section 2). The port speaks TLS 1.3 only, sends `[leaf, identity certificate]`, issues no session tickets (section 5.1) and serves only the two box routes. Every other path gets `404`.
- The fleet port asks no client for a certificate, so the UI pins no box yet. No box or phone checks the UI's endpoint id in step 2a either: the clients learn the checks of section 5.2 in step 2b, and the Android app in its own release. Until then the fleet port does not stop another machine posing as the UI.
- The bearer works exactly as today, on both ports: a box's own key, or the shared key to enrol.
- Port `8080` keeps answering the two box routes as before, until step 2b.
- The heartbeat reply does not change. Enrolment with pins (section 7.2, steps 3 to 7), re-pair windows, the `409` and `426` rules, section 8 and the box side of section 3 wait for step 2b. iroh is step 3.
- The Fleet page shows the UI's endpoint id: the short form, and the full id to copy. The block under **Add a box** adds two lines and keeps the old ones:

    ```text
    CASHPILOT_UI_URL=http://192.168.1.10:8080
    CASHPILOT_UI_KEY=5a2fe1db0c4e7304ea22ec6fa22b1b4b9ed2c1f0a3b4c5d6e7f8091a2b3cb223
    CASHPILOT_UI_FLEET_URL=https://192.168.1.10:8443
    CASHPILOT_API_KEY=<the shared enrolment key>
    CASHPILOT_WORKER_NAME=server-name
    ```

    Current workers and Desktop skip the two new lines. A client that pins reads `CASHPILOT_UI_FLEET_URL`, until step 2b moves `CASHPILOT_UI_URL` itself to `https://` (section 7.1).
- A key file that does not parse closes the fleet port only (section 3.3). The dashboard runs, and the Fleet page says why. `CASHPILOT_FLEET_PORT=off` keeps the port closed.
- The Android app will send `client_id` = its random install id, from its next release on ([CashPilot-android#148](https://github.com/GeiserX/CashPilot-android/pull/148)). A phone that reported before then sends its old name with its install id as `new_client_id`. If the phone authenticates with its own key, the UI moves that worker row to the install id: one worker, same row, key, settings and history. Its reply carries `client_id`, so the phone sees the move and stops sending the old name. A server without this step, or one that cannot move the worker, keeps the old name for that phone.

This page is the single source for the three stacks: the Docker worker and the web UI (Python), CashPilotClub Desktop (Go) and the Android app (Kotlin). Where it says "must", every stack does exactly that. Where a stack differs, the stack is named.

## 1. What changes

Today the fleet key travels over plain HTTP on the LAN. Anyone who can read the LAN can read a box's key, and that key deploys containers on the box.

After step 2b:

- Each box and the UI hold an Ed25519 key. A box's identity is its public key.
- Pairing a box pins keys in both directions: the UI records the box's key, and the box records the UI's key.
- Every fleet connection is TLS 1.3. Each side checks the other's certificate against the pinned key. No certificate authority takes part.
- The bearer key stays. A request needs the right bearer and the right pinned key.

After step 3, the same key is also the box's iroh endpoint id. The UI, Docker workers, Desktop and phones can then reach each other through NAT with no port forward and no VPN. iroh is a setting, off by default.

## 2. The links

| Link | TLS client | TLS server | Server port, step 2 | iroh in step 3 |
|---|---|---|---|---|
| Heartbeat and earnings import | Box (worker, Desktop, phone) | UI | UI fleet port `8443` | Yes |
| Commands to a Docker worker | UI | Worker | `8081` | Yes |
| Commands to a joined Desktop | UI | Desktop | `8086` | Yes |
| Desktop as hub ("Accept workers") | Worker or phone | Desktop | `8085` | No |
| The browser to the dashboard | Browser | UI | `8080` | No |

The browser link does not change. A browser cannot pin a key. The dashboard stays on `8080` behind the login, and a user who wants it remote keeps a reverse proxy or a VPN. For that reason the boxes get their own port on the UI, `8443`. A browser never sees the self-signed certificate.

The box-facing routes on the UI are `POST /api/workers/heartbeat` and `POST /api/workers/earnings-import`. The fleet port serves only these two routes and answers `404` to every other path. From step 2b on it also serves `POST /api/workers/retire`, which a worker uses to remove itself. The dashboard port keeps serving all three to workers without a pin, and answers `426` to a worker that has one (section 7.3).

A Desktop in hub mode plays the UI's part for the boxes that report to it. Everything this page says about the UI as a server also applies to the hub.

## 3. Identities

### 3.1 The key

- Every box and every UI makes one Ed25519 key at first run. The key comes from the operating system's random source.
- The key is the 32-byte seed of RFC 8032. Its public key is 32 bytes.
- A stack never makes a new key while the key file exists. A new key is a new identity, and a new identity needs pairing again.

### 3.2 The endpoint id

The endpoint id is the 32-byte public key, written as 64 lowercase hex characters, for example `5a2fe1db…b223`. This is exactly iroh's `EndpointId` text form (`str(id)` in the iroh Python package), so step 3 needs no second identity.

The fingerprint is the endpoint id itself. Nothing is hashed. 64 hex characters fit on a line, and one value means nothing can drift.

Parsing rules for every stack:

- Lowercase the input and trim spaces.
- Accept only exactly 64 characters from `0-9a-f`.
- Refuse anything else with a message that names the setting.
- Compare the 32 bytes, never the text.

A short form for lists is the first 10 hex characters (iroh's `fmt_short`). It is only for reading. A stack never accepts or compares the short form.

### 3.3 Where the keys live

| Stack | Identity key | TLS leaf key and chain | Pins it holds |
|---|---|---|---|
| Docker worker | `/data/.identity_key` | `/data/.tls_key`, `/data/.tls_chain.pem` | The UI's endpoint id: from `CASHPILOT_UI_KEY`, and in `/data/.ui_pin` once the UI confirmed the pairing |
| UI | `/data/.identity_key` | `/data/.tls_key`, `/data/.tls_chain.pem` | Each box's endpoint id, in the `worker_identities` table |
| Desktop | The OS keychain through the existing `config` keyring helper, item `identity-key`, with the same 0600 file fallback the fleet key uses: `<AppDir>/identity_key.pem` | `<AppDir>/tls_key.pem`, `<AppDir>/tls_chain.pem` | The UI's id and identity certificate in `config.json` when joined. As hub: each box's, as the UI keeps them |
| Android | The seed, encrypted with AES-256-GCM under an AndroidKeyStore key (alias `cashpilot_identity_wrap`), in `filesDir/identity.bin` | An AndroidKeyStore EC P-256 key (alias `cashpilot_tls`, `PURPOSE_SIGN`, `DIGEST_SHA256`, not exportable). The chain is in `filesDir/tls_chain.pem` | The UI's id and identity certificate, in the settings DataStore |

File rules:

- Formats:
  - Key files hold PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`). An Ed25519 PKCS#8 file holds the 32-byte seed (RFC 8410), so the same file feeds TLS and iroh.
  - Chain files hold PEM certificates in the order of section 4.3.
- Permissions:
  - Key files are mode `0600` and belong to the user the app runs as (`cashpilot` in the images).
  - A key file that others can read (a restore with a loose mode) is set to `0600` when it loads. When the app cannot do that, because the file belongs to another user: the identity key stops the fleet link, with a message to `chmod 600` or `chown` it; the leaf key is made again.
  - Chain files and certificate files are `0644`.
- Location:
  - On Docker, the files live in the container's own `/data`, never in the shared `/fleet` volume. The UI and a worker beside it already have separate `/data` folders.
  - Android excludes `identity.bin` and `tls_chain.pem` from backup and device transfer in `data_extraction_rules.xml`, as it does for the settings file.
- Writing:
  - Write to a temporary file in the same folder, `fsync` it, then rename it into place.
  - Create the temporary file with `O_EXCL`, so two starts cannot both write one.
  - Hold an exclusive lock (`flock` on `.fleet_tls.lock`, mode `0600`, in the same folder) from loading or making the identity key until the TLS context has loaded the leaf. Two starts on one folder then never both publish an identity key or mix two leaves. When the lock file cannot be made (a read-only folder), the stack only reads files and publishes a new identity key by hard link, which never replaces one. On a filesystem without hard links, only a start that holds the lock publishes one: it creates the file with `O_EXCL` and writes it in place, which never replaces one either. A start waits at most 5 seconds for a lock another process holds. Past that, the fleet port stays closed and says to stop the other CashPilotClub on that folder: it never goes on without the lock.
- A broken key file:
  - A key file that exists but does not parse stops the fleet link.
  - The log names the file and says to restore it or delete it. Deleting it means pairing again.
  - The stack never replaces the file by itself.
- The leaf key:
  - The TLS leaf key and its chain are made again, both together, whenever either file is missing or the pair does not match. The pair does not match when the chain's identity certificate lacks the current identity key, its leaf certificate lacks the leaf key, or the chain fails the checks of section 5.2. So a new identity key always gets a new leaf, and a start that stopped between the two writes repairs itself.
  - The leaf is signed by the identity key, so a new leaf needs no new pairing.
- Encryption at rest:
  - The UI and worker files are not encrypted at rest.
  - The UI's Fernet key sits in the same `/data`, so encrypting them would add nothing.
- Backups:
  - The UI's backup and restore include `/data/.identity_key`.
  - A UI restored from backup keeps its id, so no box needs pairing again.

Each box shows its own endpoint id: the worker in a log line at start and on its status page, Desktop in Settings, and Android in Settings. A stack never logs the seed.

## 4. Certificates

Each side holds two certificates: an identity certificate and a TLS leaf.

The identity certificate is self-signed with the Ed25519 key. It is what the other side pins.

The leaf holds an ECDSA P-256 key, and the identity key signs the leaf. The TLS handshake signature uses the P-256 key. P-256 works in every TLS stack we ship. Android's platform TLS (BoringSSL through Conscrypt) does not offer Ed25519 for the handshake signature, so the design does not depend on it. The Ed25519 signatures appear only inside the certificates, where each stack checks them in its own code or through OpenSSL.

### 4.1 The identity certificate

| Field | Value |
|---|---|
| Version | v3 |
| Serial | The first 16 bytes of the public key as a big-endian unsigned integer, shifted right by one bit. If that is 0, use 1 |
| Subject and issuer | `CN=<endpoint id>`: the 64 hex characters, which is exactly the CN length limit |
| Validity | `notBefore` 2026-01-01T00:00:00Z, `notAfter` 9999-12-31T23:59:59Z |
| Public key | Ed25519 (OID 1.3.101.112) |
| Signature | Ed25519, made with the same key |
| `basicConstraints` | critical, `CA:TRUE`, `pathLenConstraint` 0 |
| `keyUsage` | critical, `keyCertSign` only |
| `subjectKeyIdentifier` | SHA-1 of the subjectPublicKey bit string (RFC 5280 method 1) |
| `subjectAltName` | URI `cashpilot://<endpoint id>` |

Every field is fixed and Ed25519 signatures are deterministic, so one stack makes the same bytes from the same key every time. Nothing relies on that. A verifier always compares the key, never the bytes.

### 4.2 The TLS leaf

| Field | Value |
|---|---|
| Version | v3 |
| Serial | 16 random bytes, positive |
| Subject and issuer | `CN=<endpoint id>`, the same as the identity certificate |
| Validity | The same as the identity certificate |
| Public key | ECDSA P-256 |
| Signature | Ed25519, made with the identity key |
| `basicConstraints` | critical, `CA:FALSE` |
| `keyUsage` | critical, `digitalSignature` only |
| `extendedKeyUsage` | `serverAuth`, `clientAuth` |
| `authorityKeyIdentifier` | `keyIdentifier` equal to the identity certificate's `subjectKeyIdentifier` |
| `subjectKeyIdentifier` | SHA-1 of the leaf's subjectPublicKey bit string |
| `subjectAltName` | URI `cashpilot://<endpoint id>` |

The far `notAfter` is deliberate. A pinned certificate that expires is an outage with no warning on an unattended box. Trust ends when the owner removes the pin.

This profile passes OpenSSL's strict chain checks (`VERIFY_X509_STRICT`, on by default in Python 3.13 and newer). We tested that, in section 11.

### 4.3 What each side sends

In both roles, client and server, a side sends the chain `[leaf, identity certificate]` in that order and signs the handshake with the leaf key.

## 5. The channel

### 5.1 TLS settings

- TLS 1.3 only, with each stack's default TLS 1.3 cipher suites.
- ALPN `http/1.1` on clients. Nothing negotiates HTTP/2.
- No SNI is needed. A server ignores the name a client sends.
- Servers issue no session tickets: Python `ctx.num_tickets = 0`, Go `SessionTicketsDisabled: true`. A resumed session skips the certificate exchange, so a box removed after its last full handshake could otherwise come back on its ticket.
- No stack ever loads the system CA store or checks a host name on a fleet link. The pin is the whole check.

### 5.2 Verifying by pin

A side accepts the other's chain only if all of these hold. This applies to servers checking clients and to clients checking servers.

1. The chain has exactly two certificates.
2. The second certificate has an Ed25519 public key, and those 32 bytes are a pinned endpoint id.
3. The second certificate's self-signature verifies with that key.
4. The first certificate's signature verifies with that key.
5. The first certificate's public key is ECDSA P-256.
6. The handshake completes. This proves the peer holds the leaf key.

Names, dates and the system CA store play no part in the check.

The Go check, as tested in section 11:

```go
func verifyPinned(raw [][]byte, pinned func(ed25519.PublicKey) bool) error {
	if len(raw) != 2 {
		return fmt.Errorf("want 2 certificates, got %d", len(raw))
	}
	leaf, err := x509.ParseCertificate(raw[0])
	if err != nil {
		return err
	}
	id, err := x509.ParseCertificate(raw[1])
	if err != nil {
		return err
	}
	pub, ok := id.PublicKey.(ed25519.PublicKey)
	if !ok || !pinned(pub) {
		return errors.New("identity is not pinned")
	}
	if err := id.CheckSignature(x509.PureEd25519, id.RawTBSCertificate, id.Signature); err != nil {
		return err
	}
	if err := leaf.CheckSignatureFrom(id); err != nil {
		return err
	}
	if k, ok := leaf.PublicKey.(*ecdsa.PublicKey); !ok || k.Curve != elliptic.P256() {
		return errors.New("leaf key is not P-256")
	}
	return nil
}
```

How each stack runs the check:

- **Go (Desktop).**
  - As a client: `InsecureSkipVerify: true` together with `VerifyPeerCertificate: verifyPinned`. With `InsecureSkipVerify` alone, nothing would be checked.
  - As a server: `ClientAuth: tls.RequestClientCert` and a `VerifyPeerCertificate` that accepts an empty chain (enrolment, section 7) and otherwise calls `verifyPinned`.
  - The pinned set is read on every handshake, so adding or removing a box needs no restart.
- **Python (UI and worker), with the standard library `ssl` module only.**
  - The trust store holds only the pinned identity certificates, loaded with `load_verify_locations(cadata=...)`. The context never calls `load_default_certs()`.
  - Settings: `check_hostname = False`, `VERIFY_X509_STRICT` on, minimum version TLS 1.3. A client uses `CERT_REQUIRED`. A server uses `CERT_OPTIONAL`, so a box that is enrolling can connect with no certificate.
  - OpenSSL then runs checks 2, 4 and 6: it matches the leaf's issuer to a pinned identity certificate and checks the leaf's signature with that key. The stack runs checks 3 and 5 itself on the verified chain (`get_verified_chain()`, Python 3.13 and newer). It runs check 1 on the chain the peer sent (`get_unverified_chain()`). OpenSSL can complete a verified chain from its trust store, so a peer that sends only its leaf still gets a verified chain of two.
  - When the pinned set changes, the UI builds a new server context. An `sni_callback` on the listening context sets `sslobj.context` to the current one for each new handshake, so adding or removing a box takes effect without a restart. We tested both directions in section 11 with blocking sockets. The Python lane must test it once more under uvicorn's asyncio transport, which hands the callback an `SSLObject`.
  - The servers run on uvicorn with `ssl_context_factory` (uvicorn 0.54).
- **Kotlin (Android).**
  - An `X509ExtendedTrustManager` runs all six steps in `checkServerTrusted`. It checks the Ed25519 signatures with BouncyCastle's `Ed25519Signer` over `getTBSCertificate()`.
  - An `X509ExtendedKeyManager` returns the AndroidKeyStore P-256 key and the chain from section 4.3.
  - OkHttp gets these through `sslSocketFactory(context.socketFactory, trustManager)`, a `hostnameVerifier` that returns true (the pin replaces the name), and `ConnectionSpec.RESTRICTED_TLS` limited to `TlsVersion.TLS_1_3`.
  - OkHttp's `CertificatePinner` is not used. It pins inside a CA-validated chain, and these chains have no CA.
  - The platform TLS stack has TLS 1.3 only from Android 10, and the app supports Android 8. So the app installs Conscrypt as the first security provider, and API 26 to 28 get TLS 1.3 too.

On `8081` a handshake that presents a certificate that is not pinned fails at TLS. On `8443` it passes when the chain is well-formed, so the server learns the id a box asks to pair with, and the app decides (sections 7.2 and 7.3).

### 5.3 The peer's identity reaches the app

The request handler needs the peer's endpoint id from the transport, never from a header the peer could set.

- Go reads `r.TLS.PeerCertificates[1]`, after `verifyPinned` passed.
- Python:
  - uvicorn 0.54 does not fill in the ASGI TLS extension. A small protocol subclass (`http=` in the uvicorn config) reads the peer chain from the transport's `ssl_object` in `connection_made`. It puts the chain into `scope["extensions"]["tls"]["client_cert_chain"]` as the ASGI spec names it, and the endpoint id into `scope["extensions"]["cashpilot.peer"]["endpoint_id"]`.
  - The endpoint id comes from the verified chain (`get_verified_chain()`): it is the key of the identity certificate that issued the leaf and matched a pin. The identity certificate the peer sent must equal that verified one, or the connection is closed. Otherwise a peer could send its own leaf with another box's public identity certificate, and OpenSSL would still complete the chain with the right one.
  - Middleware reads only `cashpilot.peer`.
  - Section 9.4 fills the same key for iroh, so one auth path serves both transports.
- Android is only ever a client, so it needs no peer id in a handler.

### 5.4 The bearer stays as a second check

Every request still carries a bearer key, exactly as today.

- On the UI and a hub: a request is accepted only if the bearer is box B's own key and the TLS peer's endpoint id is B's pin.
- On a worker and on Desktop's command port: a request is accepted only if the bearer is that box's own key. The TLS peer must also be the pinned UI.
- Either check failing gives `401`. The log says which check failed and never prints the key.

A stolen bearer is useless without the box's private key. A stolen private key is useless without the bearer.

### 5.5 What reaches a port without a client certificate

| Port | Without a client certificate | With a pinned one |
|---|---|---|
| UI fleet port `8443` | The box routes, for a box without a pin (section 7.3) | `POST /api/workers/heartbeat`, `POST /api/workers/earnings-import`, `POST /api/workers/retire` |
| Worker `8081` | `GET /api/health` over TLS. Plain HTTP follows the table in section 7.6 | Every route |
| Desktop hub `8085` | The same rule as the UI fleet port: only the enrolment heartbeat | The UI fleet port's routes |
| Desktop commands `8086` | Health only | Every route |

### 5.6 URLs

- A URL to a pinned peer is `https://host:port`. When a stack holds a pin for that peer, it verifies by the pin and never by a CA. A URL without a pin is refused on a fleet link.
- TLS must run end to end between CashPilotClub processes. A reverse proxy that terminates TLS in between breaks the pin, by design. Use TCP passthrough for the fleet port, or no proxy.
- The step 1 rule (no key over plain `http://` to a public host) still guards the legacy paths until they are removed.

## 6. Settings

| Setting | Where | Meaning |
|---|---|---|
| `CASHPILOT_FLEET_PORT` | UI | The port boxes connect to, default `8443`. The compose files publish it next to `8080` once you uncomment its line under `ports:` (opt-in in 4.0) |
| `CASHPILOT_UI_URL` | Docker worker | The dashboard address, as before. A paired worker does not use it unless it is the `https://` fleet address |
| `CASHPILOT_UI_KEY` | Docker worker | The UI's endpoint id, 64 hex characters. Setting it turns pairing on |
| `CASHPILOT_UI_FLEET_URL` | Docker worker | The fleet port, `https://<ui host>:8443`. Needed for pairing: `CASHPILOT_UI_URL` never takes its place |
| `CASHPILOT_WORKER_URL` | Docker worker | The worker's address. The UI reaches a paired worker over pinned TLS, whether the address says `http://` or `https://` |
| `CASHPILOT_IROH` | UI and worker, and the same setting in Desktop and Android | `on` or `off`, default `off`. Section 9 |
| `CASHPILOT_IROH_RELAY` | UI and worker, and the same setting in Desktop and Android | One relay URL. Empty means n0's public relays. Section 9.6 |

Desktop and Android hold the same values in their own settings, filled from the paste block.

## 7. Enrolment and pairing

Pinning is opt-in in 4.1. A 4.0 worker keeps reporting on `8080` and shows as **Legacy (unpinned HTTP)** until its owner pairs it. A later major version makes pinning mandatory.

This section and section 8 describe the server and the Docker worker. Desktop follows the same rules when it gets step 2b. A phone sends no client certificate and stays as section "Step 2a" describes it.

### 7.1 The paste block

The Fleet page, under Add a box, copies this block:

```text
CASHPILOT_UI_URL=http://192.168.1.10:8080
CASHPILOT_UI_KEY=5a2fe1db0c4e7304ea22ec6fa22b1b4b9ed2c1f0a3b4c5d6e7f8091a2b3cb223
CASHPILOT_UI_FLEET_URL=https://192.168.1.10:8443
CASHPILOT_API_KEY=<the shared enrolment key>
CASHPILOT_WORKER_NAME=server-name
```

- `CASHPILOT_UI_KEY` turns pairing on. It is a public key, not a secret. It follows the parsing rules of section 3.2, and the worker refuses to start on a value that does not parse: a typing error must not leave the box unpinned without a word.
- `CASHPILOT_UI_FLEET_URL` is the fleet port. Pairing needs it. The worker does not try `CASHPILOT_UI_URL` instead, also not when that is an `https://` address: behind a reverse proxy that address shows the proxy's certificate, so a box that reports well today would go offline.
- `CASHPILOT_UI_URL` stays, so a worker that is not paired yet can still report (section 7.4).
- Secrets can come from files: `CASHPILOT_API_KEY_FILE` and `CASHPILOT_ENROLL_TOKEN_FILE`. A key that the server issues travels in the reply and is stored only in `/data/.worker_key`. Pairing puts no secret into an environment variable, so `docker inspect` shows none, and no log line holds one.

### 7.2 Proof of the identity key

A worker with `CASHPILOT_UI_KEY` always presents its certificate chain on the fleet port. The TLS handshake proves that it holds the leaf key, and checks 1 and 3 to 6 of section 5.2 tie that leaf to its identity key. So the server learns the worker's endpoint id from the transport, with proof, before it knows a pin for it. No certificate travels in a request body.

The fleet port therefore accepts a well-formed chain whose identity is not pinned, and hands the endpoint id to the request handler. That id alone opens nothing. The table in section 7.3 decides, and an id without a pin can only send a heartbeat.

The worker checks the server's chain against `CASHPILOT_UI_KEY` in the handshake, before it sends a byte of the request.

### 7.3 What the server does with a request

"Own key" is the worker's key. "Approved" means that the server admits exactly this endpoint id for this row right now: `approved_id` equals it and `approved_until` has not passed on the server's clock (section 8.1).

A worker **with** a confirmed pin:

| Port | Endpoint id | Key | Answer |
|---|---|---|---|
| `8080` | none | own | `426`. The Fleet page shows it (section 8.5) |
| `8080` | none | shared key or token | refused |
| `8443` | none | any | `426` for its own key, refused for the others |
| `8443` | the pin | own | accepted |
| `8443` | another id, approved | own | **the pin is replaced**, accepted |
| `8443` | another id, not approved | own | `409`, and the id is recorded |
| `8443` | an approved id | shared key | the reply carries the worker's key again. The pin stays as it is |
| `8443` | not approved | shared key or token | `409`, and the id is recorded |

A worker **without** a pin:

| Port | Endpoint id | Key | Answer |
|---|---|---|---|
| `8080` | none | own | accepted, Legacy |
| `8443` | none | own | accepted, Legacy. Phones and step 2a clients do this |
| `8443` | not approved | own | accepted, Legacy, and the id is recorded for the owner |
| `8443` | approved | own | **the pin is confirmed**, accepted |
| `8443` | approved | shared key | the reply carries the worker's key. The pin is not confirmed yet |
| `8443` | any | shared key or token, for a `client_id` that has no row | a new worker: enrolled, and its id is approved for the 24 hours an enrolment may take |

- An existing row never gets a pin from its own key or from the shared key alone. Only the owner's approval, for one exact endpoint id, admits one. There is no trust on first use for a box the server already knows.
- A new worker needs no approval, because no row exists that somebody could take over. The shared key or the one-time token admits it, as it does today.
- The pin is confirmed in one transaction, which reads `approved_id` and `approved_until` again. An approval that ran out a moment before does not count. An id that shows up after the approval waits for an approval of its own.
- An id is recorded only when the request carried a valid key for that row. A stranger cannot fill the page with ids.
- A row whose first enrolment came with an endpoint id, and is not finished, is refused on `8080` and refused to every other id. Otherwise a holder of the shared key could finish that enrolment without the pin. This also holds after the approval ran out. The worker itself is then refused too, so the row shows its id next to **Pair**, and **Back to Legacy**, which ends the binding. When the enrolment is older than 24 hours, the worker can join after that only once its row is removed, as in 4.0. This happens to a worker that joined on `8443`, went offline before its second report and came back after more than 24 hours: it waits until the owner presses **Pair**.
- An endpoint id belongs to one row. An id that is the pin or the approved id of another row is refused with `409` and cannot be approved (section 8.6).
- `426` and `409` are not `401` on purpose. A worker drops its own key after ten `401` answers in a row, and none of these cases means that the key is unknown.

**An existing worker waits as Legacy, not offline.** An earlier version of this page answered a waiting worker with `409` until the owner approved it. Pinning is opt-in, and that worker was accepted with the same key a minute before, so refusing it would only take a working box down.

**Pairing keeps the worker's key.** An earlier version issued a new one. The new key closed nothing: once the pin is confirmed, a key that somebody read on the LAN earlier opens no port, because each port also needs the pinned identity. But it could lock a box out: a worker rolled back alone has its old key, the server would no longer know it, and could only answer `401`. The limit of keeping it: if the owner goes **Back to Legacy** (section 8.5), a key that was read on the LAN before the pairing works on `8080` again. To get a new key, remove the worker and add it again.

### 7.4 When the fleet port does not answer

A worker with `CASHPILOT_UI_KEY` tries the fleet port first. It reports on `CASHPILOT_UI_URL` instead only when **all** of these hold:

- the connection to the fleet port could not be made. A server that answers with another key is not that: the worker then sends nothing and says so
- this worker has its own key already, so it is an existing Legacy worker. A new box never sends the shared key or a token over plain HTTP when it was given `CASHPILOT_UI_KEY`
- this worker was never paired: `/data/.ui_pin` does not exist
- `CASHPILOT_UI_URL` is an address the plain-HTTP rule of step 1 allows

That heartbeat carries `"fleet_link": "closed"`, and the Fleet page shows **Not pinned: port 8443 closed**. The row also says what to do. The page shows the same badge for every unpinned worker while the server's own fleet port is off or failed.

A worker that has `CASHPILOT_UI_KEY` but no `https://` address in `CASHPILOT_UI_FLEET_URL`, and was never paired, also keeps reporting on `8080`. Its heartbeat carries `"fleet_link": "no_fleet_url"`, and the row says which two lines to copy.

A paired worker never falls back. When the fleet port is closed it goes offline. Its log and its own status page say why; `/api/health` only says that the connection failed.

An existing worker that cannot read or write its key files, and was never paired, also keeps reporting on `8080`. Its heartbeat carries `"fleet_link": "no_key_pair"`, and the page shows **Not pinned: no key pair**.

### 7.5 The pairing, step by step

1. The worker sends its normal heartbeat to `8443`, with its certificate and its own key. The answer says `"fleet_link": "waiting"`.
2. The owner approves the id on the Fleet page.
3. The next heartbeat confirms the pin. The answer says `"fleet_link": "pinned"`. From here on `8080` refuses the worker, and the server reaches it only over pinned TLS.
4. The worker writes the server's endpoint id to `/data/.ui_pin`. From here on its port `8081` refuses plain HTTP, and it never reports on `8080` again.

A worker without a key of its own (a new one, or one that lost `/data/.worker_key`) first gets its key in the answer of an approved heartbeat, and sends the next heartbeat with it at once. That one confirms the pin.

Any answer can get lost, and nothing breaks:

- The answer of step 3: the server has the pin, the worker does not know it yet. Its next heartbeat is a normal pinned one and gets the same answer. Until then `8081` serves both plain HTTP and pinned TLS, so the server's TLS commands work already.
- The answer that carried a key: the worker asks again with the shared key or its token and the same certificate, and gets the **same** key.

Nothing on the box restarts for a pairing. Containers keep running, and the server and the worker accept each other's key before, during and after it. Setting `CASHPILOT_UI_KEY` recreates the worker's container once, as every setting does; earners do not depend on that container.

### 7.6 Port 8081 of the worker

One listener serves both protocols and tells them apart by the first byte: a TLS record starts with `0x16`, and no HTTP method does.

| State of the worker | Plain HTTP | TLS |
|---|---|---|
| No `CASHPILOT_UI_KEY` and never paired | every route, as in 4.0 | refused |
| `CASHPILOT_UI_KEY` set, not paired yet | every route, as in 4.0 | pinned server: every route. No certificate: `GET /api/health` only |
| Paired (`/data/.ui_pin` exists) | `GET /api/health` only; `426` for the rest | the same |

- The health answer is open to everyone, as in 4.0. It says whether the worker is well and holds no key, address or name of an earner.
- A client certificate that is not the pinned server's fails in the handshake.
- The worker's bearer key is still checked on every route that needs it today.
- An upgraded connection, such as a browser viewer, runs inside the same TLS session and follows the same checks.
- `/data/.ui_pin` wins over the settings. A paired worker whose `CASHPILOT_UI_KEY` was taken out stays paired. A worker whose `CASHPILOT_UI_KEY` names **another** server deletes `.ui_pin` at the next start and waits for that server to pair it.
- A paired worker whose identity files cannot be read serves only the health answer and sends nothing. Its log names the file.

The container health check is `cashpilot-worker probe-health --port 8081`. It asks `GET /api/health` over plain HTTP on the container's own loopback address, which answers in every state of the table. It needs no TLS there, sends no key and reads no secret, so it works before pairing, after it and after a restart.

## 8. Pairing an existing box

### 8.1 The upgrade

1. The owner publishes the server's port `8443` and updates the worker to 4.1. Nothing changes yet: the worker reports on `8080` and shows as **Legacy (unpinned HTTP)**.
2. The owner adds `CASHPILOT_UI_KEY` and `CASHPILOT_UI_FLEET_URL` from the Fleet page to the box and recreates the worker.
3. The worker reports on `8443` with its certificate. The server keeps it as Legacy, records the endpoint id, and the row shows the short id next to **Pair**. The box keeps its key, its history and its commands while it waits.
4. The owner compares the id with the one the worker prints in its log at start and presses **Pair**. The page asks for that comparison: somebody who read the worker's key on the LAN can present an id of their own, and can keep replacing the one on the page. The ids are shown in full where the owner compares them. That opens a window for that `client_id` **and that endpoint id only**. It closes when the pin is confirmed, or after 30 minutes on the server's clock. The request names the full id the owner saw, and the server stores exactly that one, never "the last one presented". So an id that changed in between is not approved.
5. The next heartbeat starts the pairing of section 7.5. The row shows **Pinned**.

Only an owner who is signed in can press **Pair**. An API key cannot.

### 8.2 A box that lost its key

A paired box that got another identity key is refused with `409`. The server records the new id, and the row shows it next to **Pair**. After the owner approves it, the next heartbeat replaces the pin. The old pin stays in force until then. If the box lost `/data/.worker_key` too, it uses the shared key inside the window.

A box that lost its whole `/data` has a new `client_id` and enrols as a new box. The owner removes the old row.

The box logs: "The server does not accept this worker's key pair yet. On the Fleet page, compare the id `<short id>` and press Pair on this worker."

### 8.3 A server that lost its key

A server restored from its backup keeps its key, and nothing changes.

A server rebuilt with no backup has a new id. Every paired worker refuses it in the handshake and logs: "The server at `<host>` answered with another key than CASHPILOT_UI_KEY. If you rebuilt the server, set CASHPILOT_UI_KEY to the id on its Fleet page and recreate this worker." The owner pairs every box again.

### 8.4 Removing a box

Removing a worker deletes its row, its key and its pin in one transaction. Right after it, the server closes every open connection of that worker in both directions: the fleet connections it opened, and the commands and viewers the server opened to it. Its next request has a key nobody knows and gets `401`. No restart is needed.

There is no key rotation apart from pairing again.

### 8.5 Rolling back to 4.0

Restore the `pre-4.1.0` backup on the server **and** on every paired worker. The worker's restore removes `.ui_pin`. After a new upgrade the worker is Legacy until its owner pairs it.

When only one side went back, nobody has to edit a file or the database:

| What happened | What the owner sees | The way out |
|---|---|---|
| Only the worker went back to 4.0 | The server answers `426`. The row says that this worker reports over plain HTTP again and is refused | Update the worker again, or press **Back to Legacy** |
| Only the server's data went back, still 4.1 | The worker keeps reporting on `8443`. The row says that the worker is paired with this server, but the server does not know it. Commands fail until then | Press **Pair** |
| Only the server went back to 4.0 | The worker's log says that it refused a plain HTTP command because it is paired, and names the command in the next column | `docker exec <your worker container> cashpilot unpair` |

- A restore keeps the worker's key pair; only the pin goes. So a worker whose settings still hold `CASHPILOT_UI_KEY`, and whose server still has the pin, is paired again with its next heartbeat. To stay on Legacy, take that line out and press **Back to Legacy**.
- **Back to Legacy** needs an owner who is signed in, and a confirmation. The confirmation says to use it only after a rollback the owner did themselves: somebody who copied the worker's key could cause the same message. It removes the pin and the approval, and closes the worker's open connections and streams.
- `unpair` deletes `/data/.ui_pin`. The running worker notices within seconds, closes its open streams and accepts plain HTTP again. It needs no answer from the server. It needs a shell on the box, and whoever has that can already read every key there. A server that still has the pin pairs the worker again with its next answer: in that case use **Back to Legacy** there.

### 8.6 Two workers with one identity

An identity belongs to one worker. A copied `/data` folder breaks that. The server never lets the copy take the first worker's pin or its row.

- **The copy has another `client_id`** (only the key files were copied, or `.worker_id` was deleted). Its enrolment is refused with `409` and makes no row. If it has a Legacy row of its own, it stays Legacy, and its id cannot be approved. The row says which worker owns the identity.
- **The copy has everything**, `client_id` and worker key too. No secret tells the two apart. Each worker process therefore sends a random `run_id`, and the server stores which process holds the row and the address it came from.
  - A new process from the **same** address and with the same worker URL is a restart, and is accepted at once.
  - A new process from **another** address waits while the first one still counts as reporting: `409`, and nothing else happens. It is accepted once the first one was silent for 90 seconds. This is the normal case of a worker that restarted with a new address (Docker, DHCP): it recovers by itself within two or three heartbeats, keeps its key, its earners keep running, and nothing warns of a copy.
  - Only when the first process reports **again** after the second one appeared is it a copy, and only then does the page warn. A copy is never accepted while the original runs. The 90 seconds also count from the server's start, so a copy cannot win the row by being first after a restart. If the last report lies in the future, because the server's clock was set back, only the time since the server's start counts.
  - Two copies behind one address with the same worker URL look like a restart. The server finds out when the first process reports again after the second one: it gives the row back to the first and refuses the second by its `run_id`. In that minute the row can show the copy's containers.

  The row says that a copy was refused, and from which address. The copy logs: "Another worker already uses this worker's identity. This /data folder looks like a copy. Give this worker an empty data folder, so it joins as a worker of its own."

## 9. Step 3: iroh

### 9.1 One identity

- The iroh secret key is the 32-byte seed from the identity key file.
- The iroh endpoint id is the identity's public key, which is the pin.
- In the Python package: `EndpointOptions(secret_key=seed)` and `ep.id().to_bytes()`.
- We checked that the id is the Ed25519 public key that `cryptography` derives from the same seed, and that signatures verify across the two (section 11).

### 9.2 ALPN

`cashpilot/fleet/1`, as bytes. A change to the wire format needs a new ALPN, `cashpilot/fleet/2`. A peer that offers another ALPN is refused at the handshake (tested).

### 9.3 Which links use iroh

- The UI and a Docker worker: heartbeats and commands.
- The UI and a joined Desktop: heartbeats and commands.
- An Android phone to the UI: heartbeats. A phone on mobile data must reach the UI, and iroh lets it do that without a VPN.

The hub links and the browser stay on pinned TLS and the dashboard port.

### 9.4 What travels over iroh

- iroh's own QUIC handshake already authenticates both ends by endpoint id. So no X.509 TLS runs inside it.
- Each request is one bidirectional stream:
  - The dialer writes one HTTP/1.1 request with `Connection: close` and finishes its send side.
  - The acceptor reads the request and serves it through the same app, with `cashpilot.peer.endpoint_id` set to `conn.remote_id()`.
  - The acceptor writes the response and finishes.
- One QUIC connection per peer stays open and carries many streams.
- The routes, the bearer check and the pin check of section 5.4 are the same as on TLS.

The accept rule is checked at `accept`, before any stream is read:

- The UI accepts any pinned box. It also accepts an unpinned id for exactly one request: the enrolment heartbeat of section 7.2, step 3. There, the key in `identity_cert` must equal the connection's remote id.
- A worker and a Desktop accept only the pinned UI.
- Anything else is closed with application error code 1.

### 9.5 Addressing

- A box dials the UI by `CASHPILOT_UI_KEY`, and the UI dials a box by its pin. Neither needs an IP address.
- With n0's relays, the dialer passes `EndpointAddr(id, None, [])` and lets n0's discovery find the peer. With the user's own relay, it passes `EndpointAddr(id, relay_url, [])`. Both forms are tested.
- When iroh is on and a box also has a pinned-TLS URL, a request whose iroh dial fails goes over TLS, and the failure counts (section 9.7). A request that failed after it was sent is not sent again over TLS. With iroh off, nothing changes from step 2.

### 9.6 Relays

- By default iroh uses n0's public relays, `preset_n0()`. We run no relay for users.
- For the user's own relay, set `CASHPILOT_IROH_RELAY=<https url>`. The endpoint then binds with `RelayMode.custom_from_urls([url])`, and dials pass that relay URL in the `EndpointAddr`. The UI, its boxes and its phones must all use the same relay.
- iroh is off for users by default. Our own fleet and test beds turn it on, so it gets used for real. The default stays off until it has held for weeks.

### 9.7 Recovery: N = 5

An endpoint that is up but stalled is the failure we hit ourselves: hours with the process alive and nothing getting through. So every long-lived endpoint supervises itself.

- A failure is either of these:
  - A failed dial: a `connect` that raises, or that does not finish within 30 seconds.
  - A failed request on an open connection. Opening the stream, writing the request or reading the response raises. Or the response does not end within the timeout that the TLS path uses for that request, which is 15 seconds for a heartbeat.
  - After a failed request, the dialer closes that connection, so the next request dials again.
- A failed request is never replayed. Its caller sees a failure, as it does today when an HTTP request times out. A command whose result is unknown stays unknown, and the existing deploy deadline settles it.
- A box or a Desktop counts failures in a row. Only a completed request resets the count. An inbound connection from the UI does not, because it does not show that the box can reach the UI.
- The UI counts failures in a row for each box. A completed request to that box, or a heartbeat from it, resets that box's count. Traffic with other boxes does not.
- At 5 failures in a row, the supervisor closes the endpoint (`ep.close()`, at most 10 seconds) and binds a new one with the same key. On the UI, a box whose count reaches 5 recycles the endpoint, but the same box can cause at most one recycle every 30 minutes. So a dead box costs the others one short reconnect each half hour. Another box that stalls has its own allowance, and it gets a fresh endpoint within its own 5 failures.
- If that close does not return, the process exits with status 75. Docker's restart policy restarts the container, and on Desktop the app restarts its sidecar.
- The same recycle happens when `ep.addr().relay_url()` stays `None` for 5 minutes. An unreachable relay raises no error, so this field is the only sign.

Why 5:

- A box sends a heartbeat once a minute, and each failed one fails within 30 seconds at most. So 5 failures take about 5 minutes, whether the dial or the request stalls.
- A UI update or restart takes one or two heartbeats. 5 is above that, so a routine restart does not recycle every box's endpoint.
- The worker reports itself unhealthy after 12 missed heartbeats. 5 is below that, so the endpoint is recycled before the container is flagged.
- The stalls we saw lasted hours. 5 minutes is the most any one of them can now last.

Android is different:

- Each WorkManager run binds a fresh endpoint and closes it at the end, so the count does not carry across runs.
- Within a run, one failed dial sends that heartbeat over TLS when the phone has a TLS URL. Otherwise it waits for the next run.

No iroh release fixes the stall issues that are open today (n0-computer/iroh #4476, #4707, #4603, #4656). This recycle is the guard until one does.

### 9.8 Python: in-process, on Debian

The official wheel works on Debian, so the worker and UI images move from Alpine to Debian and use iroh in-process. The evidence is in section 11.

- Base image: `python:3.15-slim-trixie`, pinned by digest, as the Dockerfiles pin today.
- Install: `iroh==1.2.0` from PyPI, locked in `uv.lock`. PyPI has wheels only (`py3-none-manylinux_2_28_x86_64` and `_aarch64`), with no sdist and no musl wheel. That is why Alpine is out.
- Size:
  - The Debian base is about 44.5 MB compressed, against 20.0 MB for `python:3.15-alpine`.
  - The iroh wheel is about 7 MB compressed and 19 to 20 MB installed.
  - Measure both images against the 100 MB rule before the switch merges.
- Debian has no `su-exec`, so the entrypoint drops root with `setpriv` (util-linux, in the slim image) instead.

### 9.9 Desktop: a sidecar

Go has no official iroh binding, so Desktop ships a small Rust sidecar, `cashpilot-iroh`. It is built on the iroh crate at the iroh core version that iroh-ffi 1.2.0 builds against, read from that release's `Cargo.lock`.

- There are two listeners. The sidecar listens on the dial socket, for outbound requests. Desktop listens on the inbound socket, for streams the sidecar accepts.
- Start:
  - Desktop opens its inbound socket first, then starts the sidecar and writes the 32-byte seed to its stdin.
  - Arguments: `--alpn cashpilot/fleet/1`, `--relay <url>` (absent means n0), `--dial-socket <path>` and `--inbound-socket <path>`.
  - On macOS and Linux, both are Unix sockets of mode 0600 in AppDir. Only the user can connect, so no token is needed.
  - On Windows, both are TCP on 127.0.0.1, so each direction needs a token:
    - Desktop binds its inbound port and passes `--inbound-socket 127.0.0.1:<port>`. After the seed, it writes its own 32-byte hex token as one line on stdin.
    - The sidecar binds `--dial-socket 127.0.0.1:0`, then prints the port it bound and its own 32-byte hex token on stdout.
    - Each side sends `TOKEN <the other side's hex>\n` first on every connection it opens, and closes any connection whose first line is not its own token.
- Inbound:
  - For each stream the sidecar accepts, it connects to Desktop's inbound socket and writes `PEER <64 hex>\n`. Then it pipes bytes both ways.
  - Desktop reads that line as the peer's endpoint id and serves HTTP on the rest of the stream.
  - Desktop applies the accept rule of section 9.4 and closes a stream from a peer it does not accept.
- Outbound:
  - Desktop connects to the sidecar's dial socket and writes `DIAL <64 hex>\n`.
  - The sidecar answers `OK\n` and then pipes, or answers `ERR <reason>\n` and closes.
- Recovery: the sidecar runs the rule of section 9.7 and exits with status 75. Desktop restarts it whenever it exits.

### 9.10 Android

Android uses the `computer.iroh:iroh-android:1.2.0` AAR from Maven Central. It is 22.9 MB before ABI splits, so ship per-ABI APKs or an App Bundle.

## 10. Libraries per stack

| Stack | TLS | Certificates and Ed25519 | iroh |
|---|---|---|---|
| Python (UI, worker) | Standard library `ssl` on the image's OpenSSL 3. Servers on uvicorn 0.54 with `ssl_context_factory`. Clients on httpx with an `ssl.SSLContext` | `cryptography` 50.0.2 (already locked): `Ed25519PrivateKey`, `ec.SECP256R1`, `x509.CertificateBuilder` | `iroh` 1.2.0 (PyPI, iroh-ffi) |
| Go (Desktop) | `crypto/tls` with `VerifyPeerCertificate` (Go 1.26) | `crypto/ed25519`, `crypto/ecdsa`, `crypto/x509` (`CreateCertificate` with an Ed25519 parent). The identity goes in the keychain through `zalando/go-keyring`, already used for the fleet key | The `cashpilot-iroh` Rust sidecar (section 9.9) |
| Kotlin (Android) | OkHttp 5.5.1 (through ktor-client-okhttp 3.6.1) with a custom `X509ExtendedTrustManager` and `X509ExtendedKeyManager`. `org.conscrypt:conscrypt-android` 2.10.0 as the first provider, for TLS 1.3 on API 26 to 28 | `org.bouncycastle:bcprov-jdk18on` and `bcpkix-jdk18on` 1.87: `Ed25519Signer`, `X509v3CertificateBuilder`. AndroidKeyStore for the P-256 key and the wrapping key | `computer.iroh:iroh-android` 1.2.0 |

## 11. Evidence

### 11.1 The iroh wheel on Debian

Tested on 2026-11-27 with Docker on an arm64 Mac mini. linux/arm64 ran natively and linux/amd64 under emulation.

- The package:
  - `iroh` 1.2.0 (2026-10-22) is the newest release on PyPI and on iroh-ffi's GitHub releases.
  - Its wheels are `iroh-1.2.0-py3-none-manylinux_2_28_x86_64.whl` (7,198,245 bytes) and `…_aarch64.whl` (6,950,433 bytes), built by maturin 1.15.0.
  - They are tagged `py3-none`, so one wheel serves every CPython 3. They need glibc 2.28 or newer.
- The base image is `python:3.15-slim-trixie` (Python 3.15.2, glibc 2.41), index digest `sha256:63bb298d2b7b88f176f51b5189f54ce6535c997682ea70885d2132f5d473a8a5`.
- The install command is `pip install --no-cache-dir --only-binary=:all: iroh==1.2.0`. pip printed `Downloading iroh-1.2.0-py3-none-manylinux_2_28_aarch64.whl (7.0 MB)` on arm64 and the `x86_64` wheel (7.2 MB) on amd64, then `Successfully installed iroh-1.2.0`.
- On `python:3.15-alpine`, pip printed `ERROR: Could not find a version that satisfies the requirement iroh==1.2.0 (from versions: none)`. It fails the same way without `--only-binary`, because there is no sdist.
- The echo test:
  - A server container and a client container on one Docker network ran the test. The client sent `hello` over ALPN `cashpilot/fleet/1` and read it back.
  - Three dial forms passed on both architectures: a full ticket, relay URL only, and id only through n0 discovery.
  - A second arm64 run passed 15 times out of 15.
  - A custom relay map (`preset_minimal()` with `RelayMode.custom_from_urls`) also passed.
  - A client offering another ALPN was refused with `peer doesn't support any known protocol`.

```text
arm64  ticket      echo=b'hello' OK connect=4.0ms    rtt=1.7ms
arm64  relay-only  echo=b'hello' OK connect=221.7ms  rtt=89.4ms
arm64  id-only     echo=b'hello' OK connect=221.1ms  rtt=89.0ms
amd64  ticket      echo=b'hello' OK connect=86.7ms   rtt=15.5ms
amd64  relay-only  echo=b'hello' OK connect=300.7ms  rtt=104.2ms
amd64  id-only     echo=b'hello' OK connect=320.6ms  rtt=95.2ms
```

The core of the two processes:

```python
# server
ep = await iroh.Endpoint.bind(
    iroh.EndpointOptions(preset=iroh.preset_n0(), secret_key=seed32, alpns=[b"cashpilot/fleet/1"])
)
await ep.online()
while (inc := await ep.accept_next()) is not None:
    conn = await (await inc.accept()).connect()
    bi = await conn.accept_bi()
    data = await bi.recv().read_to_end(1024)
    await bi.send().write_all(data)
    await bi.send().finish()
    await conn.closed()

# client
ep = await iroh.Endpoint.bind(iroh.EndpointOptions(preset=iroh.preset_n0()))
conn = await ep.connect(iroh.EndpointAddr(server_id, None, []), b"cashpilot/fleet/1")
bi = await conn.open_bi()
await bi.send().write_all(b"hello")
await bi.send().finish()
assert await bi.recv().read_to_end(1024) == b"hello"
```

Known limits of this evidence:

- One early failure: in the very first run, one relay-only dial failed and the server, which had no error handling yet, stopped. All 21 relay-only and id-only dials after that passed. We cannot tell if it was a passing relay fault.
- One network: both containers sat on one Docker network, so traffic moved to the direct path after the relay handshake. Behaviour across real NATs is not shown here.

### 11.2 Pinned TLS across Python and Go

Tested on 2026-11-27 with Python 3.13 on OpenSSL 3.5.5, `cryptography` from the lockfile, and Go 1.27. The certificates follow section 4 exactly.

- Python against Python:
  - A pinned box connected with and without SNI.
  - A box with no client certificate reached the server, as enrolment needs.
  - A box with a certificate that was not pinned was refused at TLS.
  - A client pinning the wrong UI refused the server.
  - After the `sni_callback` swapped in a context without the box, the box was refused. A box added in the same swap was accepted.
- Go server, Python clients:
  - A pinned box was accepted with 2 peer certificates.
  - A box with no client certificate was accepted with 0.
  - A box that was not pinned was refused: `identity … is not pinned`.
- Python server, Go clients:
  - A box pinning the right UI read `hi`.
  - A box pinning another key refused the server: `identity … is not pinned`.

The Android lane must repeat the Go-server and Python-server cases from a device on API 26 and API 36 before its PR merges.

## 12. Tests every stack carries

Each case must fail when its check is removed. Prove that once by breaking the check and watching the test go red.

- Verifying by pin, on `8443` and on `8081`: accept a valid pinned chain. Refuse each of these:
  - an unpinned identity. On `8443` the handshake passes and the request is refused (section 7.2). On `8081` the handshake fails
  - a leaf signed by another key
  - a leaf with an Ed25519 or RSA key
  - a chain of one or three certificates, as the peer sent it
  - an identity certificate whose self-signature is broken
  - a peer that does not hold the leaf's key
  - TLS 1.2
  - an endpoint id of 63 or 65 characters, or one that is not hex
- The same checks in the client role: a worker refuses a server with another key and sends it nothing, and a server refuses a worker with another key and sends it nothing.
- Every row of the two tables in section 7.3.
- Pairing:
  - An existing worker that presents an unapproved id stays Legacy and keeps working.
  - Inside the window, refuse every endpoint id but the approved one. Refuse the approved one after the window closed.
  - Lose the answer that confirmed the pin, and the answer that carried a key. The worker pairs in both cases, and gets the same key again in the second.
  - Check `approved_until` when the pin is confirmed, not when the owner pressed the button. Close the window when the pin is confirmed.
  - Keep the old pin in force while a new id waits.
  - Refuse the shared key on `8080` and with another id for a new worker whose enrolment with an id is not finished.
- Two workers with one identity: every case of section 8.6.
- One side rolled back: every row of the table in section 8.5.
- No way down:
  - After the pin is confirmed, `8080` refuses the worker's key with `426` on every box route.
  - A paired worker sends nothing to `8080` when `8443` is closed, and when `CASHPILOT_UI_KEY` was taken out.
  - A new worker with `CASHPILOT_UI_KEY` sends its shared key only over the pinned connection.
  - A paired worker answers plain HTTP, and TLS without the server's certificate, only on `GET /api/health`.
- The bearer: refuse box A's bearer on box B's certificate, and box A's certificate with box B's bearer. Refuse box A's leaf sent with box B's identity certificate. On `8081`, refuse the pinned server without the worker's bearer.
- Legacy: a 4.0 worker enrols, reports and takes commands without any of this.
- Keys: a new identity key on a box that kept its TLS files gets a new leaf signed by it. A new leaf key stored without its chain gets both files made again.
- Removal: a removed box's open connections end at once in both directions, an upgraded one too, and its next request is refused, without a restart.
- Upgrades: an upgraded connection over pinned TLS on `8081` carries frames in both directions. A test that stops at the `101` answer proves nothing: main answered `101` before it could carry a frame.
- Health check: healthy before pairing, after pairing and after a restart. Unhealthy when the worker says `503` and when nothing listens.
- Tickets: a server issues no session ticket.
- Secrets: no worker key, shared key or token in a log line, an error text or a `Debug` output.
- iroh:
  - Refuse an unpinned id at accept, except for the one enrolment request.
  - After 5 failures in a row, recycle the endpoint. Count a request that stalls on an open connection as a failure. Fewer failures, or one completed request in between, keep it.
  - Never replay a request that failed after it was sent.
