# Configuration

<!-- Generated from rust/crates/config/src/schema.rs. Do not edit: run `CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated`. -->

Every setting is an environment variable, declared once in the configuration schema. The server and worker read it the same way. Run `cashpilot check` inside either container to see each effective value and where it came from.

## Which value wins

| Kind | Order, first wins |
| --- | --- |
| Deploy setting: addresses, ports, paths, proxy trust, endpoints | environment, then the built-in default |
| A setting the dashboard also edits: `CASHPILOT_IP_CHECKS`; on the worker `CASHPILOT_UPGRADE_MODE`, `CASHPILOT_CONTAINER_RUNTIME`, `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES`, `CASHPILOT_ISOLATION` and `CASHPILOT_EARNER_SECRETS` | environment, then the dashboard, then the built-in default. A value set in the environment shows in the dashboard as read-only |
| Box-owner locks: `CASHPILOT_PROXIED_ONLY`, `CASHPILOT_PROXY_BIND_MOUNTS` and the worker's `CASHPILOT_DRIFT_WARNINGS` | environment, then the built-in default. The dashboard cannot change them |
| `TZ` | the owner's time zone, then `TZ`, then UTC |
| `CASHPILOT_ENCRYPTION_KEY` | `CASHPILOT_ENCRYPTION_KEY_FILE`, then `<data>/.fernet_key`, then the variable, then a new key. The stored key wins over the variable, with a warning |
| `CASHPILOT_SECRET_KEY` | `CASHPILOT_SECRET_KEY_FILE`, then the variable, then `<data>/.secret_key`, then a new key |
| `CASHPILOT_API_KEY` | `CASHPILOT_API_KEY_FILE`, then the variable, then `<fleet>/.fleet_key`, then a new key. When the variable and the file disagree, the variable wins with a warning. A worker that enrols with `CASHPILOT_ENROLL_TOKEN` never reads the file, so it uses the variable or, with no key set, no shared key |
| Every other secret | `<NAME>_FILE`, then the variable, then the built-in default where there is one (the `CASHPILOT_ONCHAIN_URL_<CHAIN>` endpoints), else unset. An empty `CASHPILOT_ONCHAIN_URL_<CHAIN>` turns that chain off |

## Values

- Booleans: `1`, `0`, `true`, `false`, `yes`, `no`, `on` and `off`, in any case, with spaces trimmed.
- Lists: comma-separated. Only the legacy `CASHPILOT_ALLOWED_VOLUME_ROOTS` uses colons.
- URLs: parsed as URLs. A user name, a password, a query and a fragment are allowed; logs and `check` hide all four, and show `<address hidden>` for a value they cannot take apart. `DOCKER_HOST` accepts `unix`, `tcp` and `http` addresses (`https`/TLS, `ssh` and `npipe` are not supported in 4.0 yet).
- An empty value means unset, so the default applies. Three exceptions keep their 3.x meaning: `CASHPILOT_UPGRADE_MODE` set to spaces keeps updates locked, an empty `CASHPILOT_ACTIVITY_ASN_URL` turns the network-name download off, and an empty `CASHPILOT_ONCHAIN_URL_<CHAIN>` turns that chain's lookups off.
- A bad value refuses the start only where 3.x crashed on it, for a key new in 4.x, or when a secret that guards access or signs is not valid UTF-8, because ignoring it could put a stored, generated or default value in its place. An optional outbound secret that is not valid UTF-8, such as `CASHPILOT_TELEGRAM_BOT_TOKEN`, logs a warning and turns its feature off. Otherwise the start keeps the 3.x fallback and logs a warning. The error names the key and the value, never a secret: `CASHPILOT_COLLECT_INTERVAL: expected a whole number of minutes, got "6o" (from the environment)`.

## Server

| Variable | Default | Values | Bad value | Notes |
| --- | --- | --- | --- | --- |
| `CASHPILOT_SECRET_KEY` | generated, stored in `<data>/.secret_key` | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | Signs login sessions; it does not encrypt credentials. Order: `CASHPILOT_SECRET_KEY_FILE`, this variable, `<data>/.secret_key`, then a new key written there. Known placeholders such as `changeme` are ignored with a warning. A different key only signs everyone out. Also read from the file named by `CASHPILOT_SECRET_KEY_FILE`. |
| `CASHPILOT_SESSION_EPOCH` | `0` | a number | refuses to start | Sessions issued before this Unix time are refused. Raise it to sign everyone out. |
| `CASHPILOT_SECURE_COOKIE` | `auto` | auto, true or false | warns and uses auto | Mark the session cookie Secure. `auto` turns it on for an `https` `CASHPILOT_BASE_URL`, or for HTTPS reported by a trusted proxy. |
| `CASHPILOT_BASE_URL` | unset | an http or https URL | warns and uses unset | The dashboard's public address, such as `https://cashpilot.example`. An `https` address turns on secure cookies. |
| `CASHPILOT_TRUSTED_PROXY` | `false` | true or false | warns and uses off | Trust `X-Forwarded-Proto` and `X-Forwarded-For` from the direct peer. Turn it on only behind your own reverse proxy. |
| `CASHPILOT_BASE_PATH_PROXIES` | unset | a comma-separated list | warns and skips the bad entries | Addresses or networks, comma-separated, that may serve the dashboard under a path prefix, such as Home Assistant ingress. Netmask spellings such as `10.0.0.0/255.0.0.0` work. |
| `CASHPILOT_ENCRYPTION_KEY` | generated, stored in `<data>/.fernet_key` | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | Encrypts stored credentials. Order: `CASHPILOT_ENCRYPTION_KEY_FILE`, `<data>/.fernet_key`, this variable, then a new key written to `<data>/.fernet_key`. A stored key wins over this variable, with a warning, because a different key cannot read the stored credentials. Also read from the file named by `CASHPILOT_ENCRYPTION_KEY_FILE`. |
| `CASHPILOT_ALLOW_EPHEMERAL_KEY` | `false` | true or false | warns and uses off | Start even when the encryption key cannot be stored, so stored credentials are lost at the next restart. For recovery only. |
| `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS` | `false` | true or false | warns and uses off | Start with an encryption key that cannot read the credentials already stored. For recovery only. |
| `CASHPILOT_ADMIN_API_KEY` | unset | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | An optional bearer key with owner rights, for automation. Also read from the file named by `CASHPILOT_ADMIN_API_KEY_FILE`. |
| `CASHPILOT_READONLY_API_KEY` | unset | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | An optional bearer key that reads earnings and changes nothing, for Home Assistant, Grafana or cashpilot-mcp. Also read from the file named by `CASHPILOT_READONLY_API_KEY_FILE`. |
| `CASHPILOT_FLEET_PORT` | `8443` | a port from 1 through 65535, or off | warns; the fleet listener stays closed and the dashboard still starts | Port of the TLS listener for boxes and phones. In compose it is also the host port. `off` closes the listener: use it only where no port is mapped, such as Home Assistant. |
| `CASHPILOT_HOSTNAME_PREFIX` | `cashpilot` | text | warns and uses unset | Starts the device name that a service registers with its provider when a deploy names no host, as `<prefix>-<code of the box>`. Container names stay `cashpilot-<service>`. |
| `CASHPILOT_COLLECT_INTERVAL` | `60` | a whole number | refuses to start | Minutes between earnings collections. |
| `CASHPILOT_COLLECT_TIMEOUT` | 80% of the interval, at most 600 seconds | a number | refuses to start | Time limit in seconds for one collection run, capped at 90% of the interval. |
| `CASHPILOT_VERSION` | `dev` | text | warns and uses dev | Release tag supplied by the server image. Read once when the server starts. |
| `CASHPILOT_METRICS_ENABLED` | `false` | true or false | warns and uses off | Serve Prometheus metrics at `/metrics`. |
| `CASHPILOT_METRICS_TOKEN` | unset | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | An optional bearer token that `/metrics` then requires. Also read from the file named by `CASHPILOT_METRICS_TOKEN_FILE`. |
| `CASHPILOT_CAPTCHA_PROVIDER` | unset | `turnstile`, `hcaptcha`, `recaptcha` | refuses to start | A CAPTCHA on the sign-in page: `turnstile`, `hcaptcha` or `recaptcha`. Unset means none. It needs both keys below, or the start refuses. |
| `CASHPILOT_CAPTCHA_SITE_KEY` | unset | text | warns and uses unset | The CAPTCHA provider's site key. |
| `CASHPILOT_CAPTCHA_SECRET_KEY` | unset | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | The CAPTCHA provider's secret key. Also read from the file named by `CASHPILOT_CAPTCHA_SECRET_KEY_FILE`. |
| `CASHPILOT_UPDATE_CHECK` | `true` | true or false | warns and uses on | Check GitHub for new releases. |
| `CASHPILOT_NTFY_URL` | unset | a secret | warns; ntfy notifications are off; an unreadable or empty `_FILE` refuses to start | An ntfy topic URL for notifications. It can hold credentials, so it is treated as a secret. Also read from the file named by `CASHPILOT_NTFY_URL_FILE`. |
| `CASHPILOT_WEBHOOK_URL` | unset | a secret | warns; webhook notifications are off; an unreadable or empty `_FILE` refuses to start | A webhook URL for notifications. It can hold credentials, so it is treated as a secret. Also read from the file named by `CASHPILOT_WEBHOOK_URL_FILE`. |
| `CASHPILOT_TELEGRAM_BOT_TOKEN` | unset | a secret | warns; Telegram notifications are off; an unreadable or empty `_FILE` refuses to start | A Telegram bot token for notifications. Also read from the file named by `CASHPILOT_TELEGRAM_BOT_TOKEN_FILE`. |
| `CASHPILOT_TELEGRAM_CHAT_ID` | unset | text | warns and uses unset | The Telegram chat that receives notifications. |
| `CASHPILOT_WORKER_URL_POLICY` | `permissive` | `permissive`, `strict` | warns and uses permissive | `strict` accepts only worker addresses in `CASHPILOT_WORKER_ALLOWED_HOSTS`. `permissive` accepts any address except loopback, link-local and cloud metadata ones. In both, a public address needs `https`. |
| `CASHPILOT_WORKER_ALLOW_METADATA` | `false` | true or false | warns and uses off | Allow cloud metadata addresses as worker addresses. Leave it off. |
| `CASHPILOT_WORKER_ALLOWED_HOSTS` | unset | a comma-separated list | warns and skips the bad entries | Networks, `*.suffix` names and exact names, comma-separated, that the strict worker address policy accepts. |
| `CASHPILOT_ACTIVITY_ASN_URL` | `https://iptoasn.com/data/ip2asn-combined.tsv.gz` | an http or https URL | warns; the network-name download fails | Where the IP-to-network table for the activity view comes from. Set it empty to turn the download off. |
| `CASHPILOT_IP_REPUTATION_URL` | unset | an https URL | warns; reputation lookups are off, so every address stays unknown; an unreadable or empty `_FILE` refuses to start | An optional ipapi-compatible URL template for the IP checks, such as `https://api.ipapi.is/?q={ip}&key=<key>`. HTTPS only. It can hold an API key, so it is treated as a secret. Also read from the file named by `CASHPILOT_IP_REPUTATION_URL_FILE`. |
| `CASHPILOT_IP_CHECKS` | the dashboard's setting, else `local` | `off`, `local`, `online` | warns and uses the dashboard's setting | IP checks: `off`, `local` or `online`. Set here, it wins and the dashboard shows it read-only. The dashboard also edits it. |
| `CASHPILOT_ONCHAIN_URL_ETHEREUM` | `https://ethereum-rpc.publicnode.com` | an http or https URL | warns; that chain's lookups are off; an unreadable or empty `_FILE` refuses to start | A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret. Also read from the file named by `CASHPILOT_ONCHAIN_URL_ETHEREUM_FILE`. |
| `CASHPILOT_ONCHAIN_URL_ETHEREUM_CLASSIC` | `https://geth-at.etc-network.info` | an http or https URL | warns; that chain's lookups are off; an unreadable or empty `_FILE` refuses to start | A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret. Also read from the file named by `CASHPILOT_ONCHAIN_URL_ETHEREUM_CLASSIC_FILE`. |
| `CASHPILOT_ONCHAIN_URL_POLYGON` | `https://polygon-bor-rpc.publicnode.com` | an http or https URL | warns; that chain's lookups are off; an unreadable or empty `_FILE` refuses to start | A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret. Also read from the file named by `CASHPILOT_ONCHAIN_URL_POLYGON_FILE`. |
| `CASHPILOT_ONCHAIN_URL_SOLANA` | `https://api.mainnet-beta.solana.com` | an http or https URL | warns; that chain's lookups are off; an unreadable or empty `_FILE` refuses to start | A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret. Also read from the file named by `CASHPILOT_ONCHAIN_URL_SOLANA_FILE`. |
| `CASHPILOT_ONCHAIN_URL_BITCOIN` | `https://mempool.space/api` | an http or https URL | warns; that chain's lookups are off; an unreadable or empty `_FILE` refuses to start | A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret. Also read from the file named by `CASHPILOT_ONCHAIN_URL_BITCOIN_FILE`. |
| `CASHPILOT_ONCHAIN_URL_KASPA` | `https://api.kaspa.org` | an http or https URL | warns; that chain's lookups are off; an unreadable or empty `_FILE` refuses to start | A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret. Also read from the file named by `CASHPILOT_ONCHAIN_URL_KASPA_FILE`. |
| `CASHPILOT_ETHERSCAN_API_KEY` | unset | a secret | warns; payout receipts on EVM chains are off; an unreadable or empty `_FILE` refuses to start | An Etherscan API key for payout receipts. Also read from the file named by `CASHPILOT_ETHERSCAN_API_KEY_FILE`. |
| `CASHPILOT_UMBREL_SETUP_TOKEN` | unset | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | Umbrel only. The first-run setup token, read only while no user exists. Also read from the file named by `CASHPILOT_UMBREL_SETUP_TOKEN_FILE`. |
| `SSL_CERT_FILE` | unset | a path | warns and uses unset | A CA bundle for outbound HTTPS. |
| `SSL_CERT_DIR` | unset | a path | warns and uses unset | A folder of CA certificates for outbound HTTPS. |

## Worker

| Variable | Default | Values | Bad value | Notes |
| --- | --- | --- | --- | --- |
| `CASHPILOT_UI_URL` | unset | an http or https URL | warns; the worker cannot report | The dashboard this worker reports to, such as `http://192.168.1.10:8080`. Unset, the worker does not report, as in Desktop mode. |
| `CASHPILOT_ENROLL_TOKEN` | unset | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | A one-time enrolment token from Add a box. You can remove it after the first claim. Also read from the file named by `CASHPILOT_ENROLL_TOKEN_FILE`. |
| `CASHPILOT_WORKER_NAME` | the host name | text | warns and uses unset | The name the dashboard shows for this box. |
| `CASHPILOT_WORKER_BIND_ADDR` | unset | an IP address | warns; Docker cannot publish the worker port | The host address the compose file publishes the worker port on. The worker never advertises it; set `CASHPILOT_WORKER_URL` for that. |
| `CASHPILOT_WORKER_URL` | this machine's address on port 8081 | an http or https URL | warns; the dashboard cannot reach this worker | The address the dashboard uses to reach this worker. |
| `CASHPILOT_SECURE_VM_OF` | unset | text | warns and uses unset | Set by the Secure VM installer: the name of the box this VM serves. |
| `CASHPILOT_MINERS` | unset | a comma-separated list | warns and skips the bad entries | AxeOS and cgminer addresses on the LAN, comma-separated, such as `axeos://192.168.1.50,cgminer://192.168.1.51:4028`. |
| `CASHPILOT_WORKER_NETWORK` | detected from the hardware | `residential`, `hosting` | warns and uses detected | `residential` or `hosting`, when detection gets it wrong. |
| `CASHPILOT_EGRESS_DETECT` | `true` | true or false | warns and uses on | Look up this box's public address. |
| `CASHPILOT_EGRESS_IP` | detected | an IP address | warns and uses detected | This box's public address, when detection should not run. Private addresses are ignored. |
| `CASHPILOT_EGRESS_IP_URL` | three public lookup services | an http or https URL | warns; the public address lookup fails | One service that returns this box's public address as plain text. |
| `CASHPILOT_OWN_IP_CHECK_SECONDS` | `600` | a whole number | warns and uses 600 | Seconds between two checks that no running tunnel leaves from this box's own public address, from 10 through 3600. |
| `CASHPILOT_PROXY_BIND_MOUNTS` | unset | a comma-separated list | warns and skips the bad entries | Host folders, comma-separated, that earners may bind. The socket proxy gets the same list. |
| `CASHPILOT_COMPOSE_DIR` | unset | a path | warns and uses unset | The folder that holds the compose file, as the host sees it, without a trailing slash. The in-app update needs it. |
| `CASHPILOT_UPGRADE_MODE` | the dashboard's setting, else `announce` | `managed`, `announce` | warns and uses locked | `announce` makes this box refuse updates from the dashboard. So does any other value, spaces alone included, except `managed`. With `managed` or unset, the dashboard's setting for the box applies. The dashboard also edits it. |
| `CASHPILOT_ISOLATION` | `auto` | `auto`, `on`, `off` | warns and uses auto | LAN isolation for earners: `auto`, `on` or `off`. The dashboard also edits it. |
| `CASHPILOT_FENCE_EXITS` | unset | a comma-separated list | warns and skips the bad entries | Public IPv4 addresses and host names, comma-separated, of your other internet lines. The fence drops the earners' traffic to each of them, as it drops this box's own public address. |
| `CASHPILOT_PROXIED_ONLY` | `false` | true or false | warns and uses off | Refuse earners that would run without a proxy. |
| `CASHPILOT_EARNER_SECRETS` | unset | `env`, `file` | warns and uses env | `file` hands earner credentials to containers as files instead of environment variables, so `docker inspect` does not show them. The dashboard also edits it. |
| `CASHPILOT_PIDS_LIMIT` | `512` | a whole number | warns and uses 512 | The process limit of each earner container. |
| `CASHPILOT_CONTAINER_NETWORK` | unset | text | warns and uses unset | A Docker network for earners instead of the default. |
| `CASHPILOT_CONTAINER_DNS` | `1.1.1.1,9.9.9.9` | a comma-separated list | warns; deployments on an isolated network fail | DNS servers, comma-separated, for earners on the isolated network. |
| `CASHPILOT_CONTAINER_RUNTIME` | unset | text | warns and uses the dashboard's setting | A container runtime, such as `runsc`, for earners on bridge networking. Services on the host's network do not use it. Set here, it wins over the dashboard's choice. The dashboard also edits it. |
| `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES` | unset | comma-separated name=value pairs | warns; deployments fail | Per-service runtimes as `service=runtime`, comma-separated. The dashboard also edits it. |
| `CASHPILOT_HELPER_IMAGE` | the worker's own image | an image reference | warns and uses the worker's own image | The image of short-lived helper containers, for when the worker cannot see its own container. Otherwise they use the worker's own image. |
| `CASHPILOT_TUNNEL_IMAGE` | `drumsergio/cashpilot-tunnel:<version>` | an image reference | warns; proxied copies fail to start | The image of the proxy tunnel sidecar. It needs a fixed tag or a digest. |
| `DOCKER_HOST` | `unix:///var/run/docker.sock` | a unix, tcp or http address (`https`/TLS, `ssh` and `npipe` are not supported in 4.0 yet) | refuses to start | How the worker reaches Docker. Compose and the stores set the socket proxy, `unix:///run/cashpilot-docker/docker.sock`; leave that line as it is. |
| `DOCKER_TLS_VERIFY` | unset | text | refuses to start with a tcp:// or http:// host, a value that is not UTF-8 included; ignored with a unix:// host | TLS Docker endpoints are not supported in 4.0 yet; any non-empty value is refused by check and serve for tcp:// and http:// hosts (ignored for unix://). |
| `DOCKER_CERT_PATH` | unset | a path | refuses to start with a tcp:// or http:// host, a value that is not UTF-8 included; ignored with a unix:// host | TLS Docker endpoints are not supported in 4.0 yet; any non-empty value is refused by check and serve for tcp:// and http:// hosts (ignored for unix://). |
| `DOCKER_CONFIG` | unset | a path | warns and uses unset | The Docker client's configuration folder. |
| `CASHPILOT_MIGRATE_COMPOSE_VOLUMES` | unset | comma-separated name=value pairs | warns and skips the bad entries | Read only by the one-time owner migration: old and new volume names as `old=new` pairs. |
| `CASHPILOT_UI_KEY` | unset | text | refuses to start | The dashboard's public key, 64 hex characters, from Add a box on the Fleet page. Set, this worker asks that dashboard to pair and then talks to it over pinned TLS only. Unset on a worker that was never paired, it reports to `CASHPILOT_UI_URL` as before. To take a paired worker back to plain HTTP, press Back to Legacy on the Fleet page and run `cashpilot unpair` in its container. |
| `CASHPILOT_UI_FLEET_URL` | unset | an https URL | warns and uses unset | The dashboard's fleet port, used with `CASHPILOT_UI_KEY`. Pairing needs both. |

## Server and worker

| Variable | Default | Values | Bad value | Notes |
| --- | --- | --- | --- | --- |
| `CASHPILOT_API_KEY` | generated, stored in `<fleet>/.fleet_key` | a secret | a value that is not UTF-8 or an unreadable or empty `_FILE` refuses to start | The shared key that enrols boxes. Order: `CASHPILOT_API_KEY_FILE`, this variable, `<fleet>/.fleet_key`, then a new key written there. When this variable and the file disagree, the variable wins with a warning. Also read from the file named by `CASHPILOT_API_KEY_FILE`. |
| `CASHPILOT_FLEET_DIR` | `/fleet` | a path | warns and uses unset | Folder of the shared fleet key file. |
| `CASHPILOT_DATA_DIR` | `/data` | a path | warns and uses unset | The server's database and key files, or the worker's state files. |
| `CASHPILOT_DRIFT_WARNINGS` | `true` | true or false | warns and uses on | Warn when the containers drift from the catalog. On a worker it is the box owner's lock: `false` stops this box reporting drift. |
| `TZ` | `UTC` | text | warns and uses UTC | The time zone, as an IANA name such as `Europe/Madrid`. The owner's saved time zone wins over it. |
| `HTTP_PROXY` | unset | an http, https, socks5 or socks5h URL | warns; outbound calls fail | Honoured by every outbound call. Credentials in it are hidden in logs and in `check`. |
| `HTTPS_PROXY` | unset | an http, https, socks5 or socks5h URL | warns; outbound calls fail | Honoured by every outbound call. Credentials in it are hidden in logs and in `check`. |
| `ALL_PROXY` | unset | an http, https, socks5 or socks5h URL | warns; outbound calls fail | Honoured by every outbound call. Credentials in it are hidden in logs and in `check`. |
| `NO_PROXY` | unset | a comma-separated list | warns and uses unset | Hosts that skip the outbound proxy, comma-separated. |

## Compose only

| Variable | Default | Values | Bad value | Notes |
| --- | --- | --- | --- | --- |
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | an IP address | warns and uses unset | Compose only. The host address the dashboard port binds to. |
| `CASHPILOT_UI_PORT` | `8080` | a whole number | warns and uses unset | Compose only. The host port of the dashboard. |

## Home Assistant launcher

| Variable | Default | Values | Bad value | Notes |
| --- | --- | --- | --- | --- |
| `CASHPILOTCLUB_DATA` | unset | a path | warns and uses unset | Home Assistant add-on launcher only: its data folder. |
| `CASHPILOTCLUB_RAW_SOCKET` | unset | a path | warns and uses unset | Home Assistant add-on launcher only: the raw Docker socket. |

## Desktop

| Variable | Default | Values | Bad value | Notes |
| --- | --- | --- | --- | --- |
| `CASHPILOT_DESKTOP_DATA_DIR` | unset | a path | warns and uses unset | Desktop only: moves the whole app folder. |
| `CASHPILOT_EARNFM_SUPABASE_ANON_KEY` | unset | text | warns and uses unset | Desktop only: the EarnFM collector key. |
| `CASHPILOT_REPOCKET_FIREBASE_KEY` | unset | text | warns and uses unset | Desktop only: the Repocket collector key. |

## Names that changed

`check` lists each of these when it is set. A legacy name still works and the start says nothing, so a rollback finds the environment it had. A name that is no longer used is logged once at start and is harmless to keep.

| Variable | What 4.x does |
| --- | --- |
| `CASHPILOT_LOG` | ignored: it never changed the log |
| `CASHPILOT_PORT` | ignored: set CASHPILOT_WORKER_URL instead; while that is unset this port still goes into the advertised address |
| `CASHPILOT_ALLOWED_VOLUME_ROOTS` | legacy: still works; the current name is `CASHPILOT_PROXY_BIND_MOUNTS` |
| `CASHPILOT_PROXY_POLICY` | ignored: the socket proxy image carries its own policy |
| `CASHPILOT_IROH` | ignored: a design that is not built |
| `CASHPILOT_IROH_RELAY` | ignored: a design that is not built |
