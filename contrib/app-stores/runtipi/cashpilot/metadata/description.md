# CashPilotClub

CashPilotClub runs passive income services on your own server and shows what they earn in one web dashboard. It covers bandwidth sharing, DePIN, storage and GPU compute services.

- Start a service from the catalog with one click, with no compose file to write.
- Balances are kept as history. A balance drop is offered to you as a probable payout to confirm.
- Stored credentials are encrypted at rest.
- One worker per server and one dashboard run a whole fleet.

## Before you install

- The app runs four containers. `cashpilot-socket-proxy` mounts the Docker socket read-only and filters the worker's Docker calls.
- `cashpilot-migrate` labels older containers and volumes before the proxy starts. It sleeps with the Docker socket still mounted because Runtipi treats an exited service as a stopped app. It runs with no network or added capabilities. Once `docker logs cashpilot-migrate` ends in "Migration complete", add `CASHPILOT_MIGRATE_ON_UP=0` to the app's user config (`app.env`), then restart the app in Runtipi (stop, then start). From then on Runtipi no longer starts it.
- The migration now keeps its state in a named volume. On the first update from 3.0.0 it copies the old state from `data/migrate` into that volume once, so a migration that 3.0.0 left unfinished still completes. After that update you can delete `data/migrate`.
- The dashboard can command the worker, so keep it on your LAN or VPN and do not expose it to the internet.
- For that reason the package turns off Runtipi's reverse proxy options (public and local domains). Open the dashboard at your server's address on the app port.
- On the first visit CashPilotClub asks for a setup token. Find it in the logs of the `cashpilot` container, in the line that says "setup token". It then creates the owner account and opens the setup wizard.
- Back up `data/ui/.fernet_key` in the app's data folder. Without it the stored credentials cannot be decrypted.

## Links

- Source: https://github.com/GeiserX/CashPilot
- Documentation: https://geiserx.github.io/CashPilot/
