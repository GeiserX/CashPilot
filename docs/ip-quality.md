# IP quality per egress

Providers pay by the address they see. A home or mobile line earns. A datacenter, VPN, proxy or Tor address earns little, and some providers refuse it. CashPilotClub gives each address your earners leave from a verdict, so you can see which lines are worth running on.

It scores every egress the UI knows:

- each box's own public address, as its worker detects it;
- each proxy's exit, as the tunnel sees it from inside. This is the address a provider sees for a proxied copy, not the box's. For a rotating proxy it is the exit of its last test.

Private, CGNAT and tailnet addresses (`100.64.0.0/10`) are detection failures, not exits, and get no score.

## The verdict

| Verdict | Means |
|---|---|
| Good | A home or mobile line, confirmed by the worker or by an online check, with no flag. |
| Fair | A business line, or a line that looks like a home line from its network alone. A network name that reads like a hosting company is fair too: a name can mislead. |
| Poor | A datacenter or VPS, a VPN, a proxy, a Tor exit, or an address on an abuse list. |
| Unknown | Nothing to go on: the lists are not downloaded yet, or the address is in no network the table knows. |

The score (0 to 100) sits inside its verdict's band: good 70 to 100, fair 40 to 69, poor 0 to 39. More and stronger findings give a lower number. Hover a badge to see the reasons and where each one came from.

"Unknown" never means "clean". A list that is not downloaded counts as "not checked".

## Three modes

Settings → IP checks, which only the owner can change. `CASHPILOT_IP_CHECKS=off|local|online` on the UI container overrides the setting.

| Mode | What it does | What leaves the UI |
|---|---|---|
| Off | No score. Nothing is downloaded or sent. | Nothing. |
| **Local** (default) | Scores from lists the UI downloads in bulk, plus the network table and the worker's own guess. | No egress address. Each download names only the UI's own address to the list host, like any update check. |
| Online | Local, plus a lookup of each egress at the services below. | Each egress address, to each service that is on. Only the address. |

### Why local is the default

- No egress address leaves the UI unless you say so.
- An online lookup goes out from the UI's own address. So the service learns that one line manages all the exits it is asked about. That is the link providers use to find several accounts run by one person.
- Your fleet may include other people's lines, such as a box at a relative's home. Their addresses are personal data.
- The free lists already answer the main question: datacenter, VPN or Tor, and known abuse.
- Free online quotas are small. A default that sent every address would run out in a day on a real fleet.

## What the lists are

All are downloaded over HTTPS, size-capped, and kept beside the database in the data folder. A download never follows a redirect to plain HTTP. A failed download keeps the previous copy. In local and online mode, the UI connects to the hosts below. Allow them if you filter outbound traffic.

| List | Downloaded from | Refresh | License |
|---|---|---|---|
| Network table (ASN, network name, country) | `iptoasn.com` ([iptoasn.com](https://iptoasn.com/)) | weekly | PDDL 1.0 (public domain) |
| Datacenter and VPN ranges and networks | `raw.githubusercontent.com` ([X4BNet/lists_vpn](https://github.com/X4BNet/lists_vpn)) | daily | MIT, built from [IPLocate](https://www.iplocate.io/) data (CC BY-SA 4.0) |
| Tor exits | `check.torproject.org` ([Tor Project bulk exit list](https://check.torproject.org/torbulkexitlist)) | every 6 hours | CC0 |
| Hijacked and criminal ranges | `www.spamhaus.org` ([Spamhaus DROP and ASN-DROP](https://www.spamhaus.org/blocklists/do-not-route-or-peer/)) | daily | Free to use, with credit to Spamhaus |
| Addresses on 3 or more threat feeds | `raw.githubusercontent.com` ([stamparm/ipsum](https://github.com/stamparm/ipsum) level 3) | daily | Unlicense |

`CASHPILOT_ACTIVITY_ASN_URL` changes where the network table comes from (see [configuration](configuration.md)).

With Activity on, the network table was already downloaded weekly. Now it is downloaded whenever IP checks are not off.

## The online services

Online mode uses each service below that can work. The UI looks up an address in the background the first time a box or a proxy reports it, keeps the answer for 24 hours, and never makes a page wait for a lookup.

| Service | Receives | Key | Free quota | CashPilotClub stops at |
|---|---|---|---|---|
| proxycheck.io | the address, and your key in the URL if you set one | optional | 100 a day without a key, 1,000 with a free key | 80 or 800 a day |
| api.ipapi.is | the address and your key, in the request body | required (without one it gives no VPN or datacenter flag) | 1,000 a day with a free account | 800 a day |
| api.abuseipdb.com | the address and your key, in a header | required | 1,000 a day | 800 a day |

- Each service gets at most one request every 10 seconds, and never more than 80% of its free daily quota, counted per UTC day and kept across restarts.
- If a service answers "too many requests", nothing more is sent to it until its `Retry-After`, or else until the next UTC day.
- A failed lookup is retried after 5 minutes, then 10, 20, and so on up to 6 hours.
- The keys are encrypted in the database like other credentials and never shown again after you save them.
- The proxycheck.io key can only go in the URL, as their API takes it no other way.
- Answers for an address no box or proxy has reported for 30 days are deleted.
- In online mode, any signed-in user who opens a page that shows scores can start a lookup, but only for the fleet's own egresses.
- A lookup never follows a redirect, so the address and your key go only to the service's own host.

`CASHPILOT_IP_REPUTATION_URL` (see [configuration](configuration.md)) still works as your own ipapi-compatible service. It is used only in online mode: there its answer counts as one more online source. In off and local mode, no address is sent to it.

What we left out, and why:

- ip-api.com's free tier answers over plain HTTP only, and its terms are for non-commercial use.
- GetIPIntel sends your email address with every query.
- DNS blocklists such as Spamhaus ZEN send the address to your DNS resolver as well. Public resolvers get an error code instead of an answer. ZEN's PBL part lists ordinary home ranges, which would mark good lines as poor.

## API

`GET /api/ip-scores` returns every known egress with its score. The fleet rows carry `egress_score` in `GET /api/workers`, the proxy cards carry `ip_score` in `GET /api/proxies`, and `GET /api/fleet/egress-groups` carries `ip_score` per group. `POST /api/ip-scores/refresh` with `{"ip": "..."}` asks for a new lookup of one known egress (owner only). It skips the 24-hour answer cache at most once per address every 10 minutes. It never skips a pause, the daily cap or a failure backoff. It returns the current score, with `state` `pending` only when a service can take the lookup now. The older `ip_quality` object stays on the responses that had it.

`egress_score` and `ip_score` are null when there is nothing to score: a phone, a box or proxy with no public address yet, the egress group of boxes whose address is not known, or an error while scoring.

The `ip_score` object:

| Field | Values |
|---|---|
| `verdict` | `good`, `fair`, `poor`, `unknown` |
| `score` | 0 to 100, or null when unknown |
| `ip_type` | `residential`, `mobile`, `business`, `hosting`, `unknown` |
| `flags` | `hosting`, `vpn`, `proxy`, `tor`, `abuse`: true, false, or null for not checked |
| `asn` | `number`, `name`, `country`, from the network table, or null |
| `reasons` | codes such as `residential_asn`, `hosting_list`, `tor_exit`, `vpn`, `drop_listed`, `ipsum_listed`, `abuse_reported`, `high_risk`, `no_data` |
| `sources` | each source that answered: `id`, `ok`, `checked_at` |
| `checked_at` | the newest successful online check, or null when only local data was used |
| `mode` | `off`, `local`, `online` |
| `state` | `fresh` (an online answer less than 24 hours old), `pending` (a lookup is queued), `local_only` (no online answer that new; an older one still counts for the verdict), `off`, `not_public` |
