# Browser desktops

Some providers pay only through a browser extension. From 4.1, a worker can run such an
extension in a Chrome of its own: a container with a desktop that you open from the dashboard,
where you sign in to the provider once. The login stays on a volume of that browser, also when
the container is replaced.

## What a browser needs

- A worker of version 4.1 or newer.
- [Network isolation](isolation.md) switched on for that worker. A browser runs only while the
  worker can prove that the fence works, and it stops when that proof is lost. A bridge of your
  own (`CASHPILOT_CONTAINER_NETWORK`) does not count, because the worker cannot know what your
  firewall does.
- No proxy. In 4.1.0, a browser uses the worker's own connection and cannot use a proxy yet. So
  none runs on a worker with `CASHPILOT_PROXIED_ONLY=true`.
- For the picture: a worker that is [paired](fleet.md) with the server, or one in the same
  Compose project. Over plain HTTP between two machines, somebody on the way could read the
  passwords you type, so there the browser does not open.

At most three screens of one browser can be open at the same time, and at most eight for each
person. The page says so when you open one more. Close a tab to make room.

## One device per household

Some providers allow one device per household, and some accept only a home connection. When you
create or start a browser, add an extension or change a browser's route, the server checks every
worker, its browsers and its containers, and refuses a second device of the same provider in the
same household.

A household is one public address, the one each worker reports
([Egress IP and per-IP limits](fleet.md#egress-ip-and-per-ip-limits)):

| The two workers report | They count as |
|---|---|
| The same IPv4 address | One household |
| Two IPv4 addresses | Two households |
| IPv6 addresses in the same /64 network | One household |
| IPv6 addresses in two /64 networks | Two households |
| One IPv4 and one IPv6 address | One household, because they cannot be compared |
| No address, for one of them | One household, because it is not known |

**If two homes count as one,** set `CASHPILOT_EGRESS_IP` on the worker without an IPv4 address to
the public IPv4 address of its home, and restart that worker. The refusal names the worker. This
is also the way when `CASHPILOT_EGRESS_DETECT` is `off`.

**If one home counts as two,** its router gives its networks different /64 prefixes, and the
workers report only IPv6. The server cannot see that they share a line. Set `CASHPILOT_EGRESS_IP`
to the same public IPv4 address on both, so that the provider's limit is kept.

When another worker does not answer, the server uses the address it reported last. In the same
household, or with an unknown address, it refuses a new extension until that worker is back or
removed, because the worker may have the device already.

An address that changes later stops nothing. Each browser concerned then shows a warning on the
page.

## Going back to 4.0

4.0 does not know these browsers. It lists each one as a service with the name `unknown`, cannot
manage it, and does not check its network fence. The steps to
[go back](upgrading.md#from-41-back-to-40) have the commands that stop
them and that delete them with their logins.
