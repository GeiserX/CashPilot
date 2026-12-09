# cashpilot-teneo-beacon

This unofficial [CashPilot](https://github.com/GeiserX/CashPilot) image runs
the [Teneo Beacon CLI](https://github.com/TeneoProtocolAI/teneo-beacon-cli),
Teneo's own headless Beacon, on Linux amd64 and arm64. Teneo publishes the CLI
with no licence, so this image does not contain it. The startup script
downloads Teneo's release at first start, like CashPilot's KRig and
SRBMiner-Multi images.

## First start

The startup script downloads the [pinned release](https://github.com/TeneoProtocolAI/teneo-beacon-cli/releases/tag/cli-v0.6.0)
for the container's platform. It needs outbound HTTPS to GitHub and its release
asset host. It checks the executable's SHA-256 before it runs it.

The script checks the cached executable on each start. It downloads a fresh
copy if the pinned version is missing or fails verification. Give each
container its own volume at `/var/lib/teneo-beacon`. The volume also holds the
Beacon's pairing and device id in `.teneo-beacon`, so keep it when you replace
the container. If you use a bind mount, give UID and GID 10001 write access.

## Pair it with your account

The default command is `--quiet`, which runs the Beacon in log mode. The first
start prints a pairing link and code to the container log. Open the link while
you are signed in at the [Expedition Hub](https://hub.teneo.pro) and confirm.
A code is valid for 5 minutes. If the pairing ever expires, the Beacon writes a
new link to the log.

## Check the version

```sh
docker run --rm --cap-drop ALL --security-opt no-new-privileges:true \
  --mount type=volume,src=teneo-beacon,dst=/var/lib/teneo-beacon \
  drumsergio/cashpilot-teneo-beacon:0.6.0-r2 --version
```

## Tags and upgrades

- `0.6.0-r2` pins an image revision. The workflow rejects changes to its image inputs.
- `0.6.0` points to the newest published revision of that Beacon version.
- From `0.6.0-r2` on, each revision is signed with Sigstore and carries build
  provenance. See "Verify an image" in the repository's `SECURITY.md`.

For a release bump, download the official `teneo-beacon-x86_64` and
`teneo-beacon-arm64` assets. Compare their SHA-256 with the release asset
digests in GitHub's API and update `BINARY_SHA256`. Reset `REVISION` to 1 for a
new version, or raise it for an image change at the same version. Update this
README when either value changes.

GitHub Actions publishes the tested image on pushes to main and syncs this
README to Docker Hub.

Source: https://github.com/GeiserX/CashPilot/tree/main/images/teneo-beacon
