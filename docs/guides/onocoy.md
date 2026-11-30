# onocoy

> **Category:** Sensors | **Status:** Beta
>
> **Website:** [onocoy.com](https://www.onocoy.com)

## Description

onocoy is a decentralized GNSS (Global Navigation Satellite System) reference station network. You connect a dedicated dual-band or multi-band GNSS receiver with a clear-sky antenna to a Linux host, and stream RTK correction data outbound over NTRIP to earn ONO tokens.

## Warnings before buying hardware

- **Uptime requirement:** Stations with **under 80% uptime earn nothing**. Plan for a reliable power supply, stable internet connection, and unattended restarts.
- **Density penalty:** A **density penalty** applies when more than **3 stations** sit within **15 to 50 km** of your location. Check the onocoy explorer map before purchasing hardware.
- **Hardware & liquidity:** A suitable GNSS receiver and roof/clear-sky antenna typically cost **EUR 150–300**, and ONO has thin daily trading volume. CashPilot makes no earnings promise.
- **Campaign deadline:** The European expansion campaign runs until **2027-01-02** (tracked via `campaign_ends: "2027-01-02"` in the catalog).

## Requirements

| Requirement | Value |
|-------------|-------|
| Hardware | USB/ACM GNSS receiver (e.g. u-blox ZED-F9P or compatible RTK receiver) + clear-sky antenna |
| Serial device | `/dev/ttyACM0` or `/dev/ttyUSB0` (opt-in passthrough, no `--privileged`) |
| Network | Outbound NTRIP only (no inbound ports required) |
| Residential IP | No |
| VPS / Datacenter | No (requires physical GNSS receiver and sky view) |
| GPU required | No |
| Supported platforms | Docker (linux/amd64, linux/arm64, linux/arm/v7) |

## Setup Instructions

### 1. Register your station

Create an account and register your GNSS reference station in the [onocoy Console](https://console.onocoy.com) to obtain your **Mountpoint**, **NTRIP Server** (`servers.onocoy.com:2101`), and **NTRIP Password**.

### 2. Connect your GNSS receiver

Plug your GNSS receiver into your Linux host and confirm which serial device node it appears as (usually `/dev/ttyACM0` or `/dev/ttyUSB0`):

```bash
ls -l /dev/ttyACM* /dev/ttyUSB*
```

CashPilot passes through **only** the explicitly configured `/dev/ttyUSB<n>` or `/dev/ttyACM<n>` device node (`rw`, without `mknod` and without `privileged: true`). Arbitrary host devices and path traversal are rejected by the worker.

### 3. Deploy with CashPilot

If the worker uses the shipped Docker socket proxy, its device allowlist also
needs the receiver's exact device path. The default policy includes TUN and GPU
devices only.

1. Open **Catalog**, filter by **Sensors**, and click **Add** on **onocoy**.
2. Set **GNSS Receiver Serial Device** to your host device (for example `/dev/ttyACM0` or `/dev/ttyUSB0`).
3. Enter your **NTRIP Server**, **Mountpoint**, and **NTRIP Password** from the onocoy console.
4. Click **Deploy onocoy**.

## Docker Configuration

- **Image:** `simeononsecurity/docker-rtklib-onocoy-rtkdirect:latest@sha256:dd7729971ab4c3ef8e7cadc130c7e47104b8a8329887b42a9dcf6bd866c1158e` (upstream only publishes `:latest`, so CashPilot pins it by multi-arch digest)
- **Platforms:** `linux/amd64`, `linux/arm64`, `linux/arm/v7`
- **Networking:** Outbound NTRIP only (`ports: []`, no host networking, `privileged: false`)
- **Serial device passthrough:** Opt-in via `docker.serial_devices: true`, strictly validated to `/dev/ttyUSB<n>` or `/dev/ttyACM<n>`

### Environment Variables

| Variable | Label | Required | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `SERIAL_DEVICE` | GNSS Receiver Serial Device | Yes | No | Host serial device (`/dev/ttyACM0` or `/dev/ttyUSB0`) |
| `NTRIP_SERVER` | NTRIP Server | Yes | No | Outbound NTRIP caster `host:port` (default `servers.onocoy.com:2101`) |
| `NTRIP_MOUNTPOINT` | Mountpoint | Yes | No | Station mountpoint from the onocoy console |
| `NTRIP_PASSWORD` | NTRIP Password | Yes | Yes | Station NTRIP password from the onocoy console |
