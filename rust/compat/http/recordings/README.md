# HTTP replays

The CashPilot 4.0.7 drivers at `93dda27bb` recorded 1,864 responses from 14
suites using their original application pins. Most use `c3c833f4`. The public
service catalog uses `7812c7bb`, and payouts use `c6eef498`. Linux still checks
out two sets of public input files, including services and translations.

Each gzip file contains JSON batches. Each batch keeps the exact JSON text for
stdin and the expected replies, plus any command arguments. Run the
[coverage checks](../../coverage/README.md) from the Rust workspace after
building the Rust replay binaries listed in the Linux job.

- The server catalog stores length and SHA-256 of the canonical JSON for its
  three largest replies. The control suite hashes one service description
  that includes a referral. It reads the original public assets
  and catalogs from disk and checks large responses by byte length and SHA-256.
- JSON comparisons preserve array order and decimal precision. Earnings and
  payouts compare `0` and `0.0` as equal, as the 4.0.7 Decimal checks did.
  Heartbeat, preferences, notifications and worker checks also distinguish
  integer and fractional representations. Gzip assets compare decoded bytes
  after verifying their compressed length.
- A mismatch identifies the suite, batch, reply and changed field. Later
  suites still run. Only successful suites write route coverage.
- The recordings retain the 4.0.7 expectations for renamed messages, isolation
  counts, environment settings and empty heartbeat rejections. The catalog
  requires the two added readers before comparing the older entries.
- Control case 359 uses the 4.0.7 server at `93dda27bb` for the owner's
  request to turn off auto-claim. It returns the slug and disabled setting.
  The older pin returned the entire claim. Case 358 still checks the
  HTTP 409 message when the owner tries to turn auto-claim on.
- Worker API help pages check the application title. Successful UI pages compare
  language, direction, theme, heading, navigation, role and import controls.
  Those partial checks receive no full HTML credit. Redirects and access
  denials keep their complete recorded responses.
