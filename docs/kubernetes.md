# Run the CashPilot Club server on Kubernetes

The Helm chart runs one server. Your Docker workers stay on their own machines
and continue to manage the containers there. The server pod has no Docker
socket and needs no Kubernetes API access.

## Install

Use Helm and kubectl from the root of a CashPilot Club checkout that contains
`charts/cashpilot`. The chart pins the server image to its `appVersion`.
Use a private namespace and a StorageClass that supports SQLite file locks
and lets UID 1000 write to the volume through group 1000.

For a fresh install, start with an empty `club.yaml` file. The default claim
requests 1 GiB from your default StorageClass. Set `persistence.size` and
`persistence.storageClass` in that file to choose different storage before installation.

Helm generates two keys in the `cashpilot-club` Secret. The server uses
`CASHPILOT_SECRET_KEY` to sign sessions and `CASHPILOT_API_KEY` to enroll workers.
Restrict access to Secrets, including Helm release history. To manage the keys
yourself, set `existingSecret` in `club.yaml` to a Secret name in the same
namespace. Supply both fields with separate, random values. Keep the values
out of Helm files and command history.

**Moving an existing server?** Stop it first. Restore its whole `/data` folder
to a claim in the new namespace and set `persistence.existingClaim` to that
claim's name. Supply the original session and enrollment keys through
`existingSecret`. The database and `.fernet_key` together let the server
recognize enrolled workers. A fresh database cannot do that with the
enrollment key alone.

```sh
helm install club ./charts/cashpilot --namespace club --create-namespace -f club.yaml --wait
kubectl -n club port-forward service/cashpilot-club 8080:8080
```

Open <http://127.0.0.1:8080>. On first use, find the one-time setup token
in `kubectl -n club logs deployment/cashpilot-club` from a private terminal.
Enter it on the welcome page to create the owner account. Keep the logs private.

## Connect Docker workers

The default ClusterIP Service serves HTTP on port 8080 inside the cluster.
A port forward only lasts while your terminal stays open. To give workers
a stable address, point a private DNS name at an internal Ingress controller.
Create a TLS Secret in the same namespace with a certificate your workers trust.
Configure the controller to enforce HTTPS and preserve the Host header.
Add the following settings to `club.yaml` and run the upgrade below.

```yaml
ingress:
  enabled: true
  className: internal
  host: club.example.org
  tlsSecretName: club-tls
```

Use the HTTPS address for the dashboard and for each worker's
`CASHPILOT_UI_URL`, here `https://club.example.org`. Workers send heartbeats to
`/api/workers/heartbeat` there. The chart disables the separate fleet listener
on port 8443.

Commands travel in the other direction. Give the server pod a private route
to each worker's `CASHPILOT_WORKER_URL` on port 8081. Set
`CASHPILOT_WORKER_BIND_ADDR` to the worker's private or VPN address.
Keep that port off the public internet. Preserve each worker's data folder
and identity when changing its settings. For a new worker, use
[one-time enrollment](fleet.md#add-a-server-with-a-one-time-token).
Check **Fleet** for both a recent heartbeat and a successful connection back.

## Back up and restore

Stop the server before taking a snapshot. Wait for its pod to disappear.

```sh
kubectl -n club scale deployment/cashpilot-club --replicas=0
kubectl -n club wait --for=delete pod -l app.kubernetes.io/instance=club --timeout=2m
```

Use your storage provider to snapshot the whole claim, including hidden files.
Keep an encrypted copy off the cluster. **Losing `/data/.fernet_key` makes
the credentials in `/data/cashpilot.db` unreadable.** Save the server Secret
in your secret manager and keep `club.yaml` with the backup. When the snapshot
finishes, start the server again.

```sh
kubectl -n club scale deployment/cashpilot-club --replicas=1
kubectl -n club rollout status deployment/cashpilot-club
```

Test a restore with a separate claim and the original keys in an isolated
namespace that cannot reach the live workers. Follow the migration steps
under Install. Check that you can sign in and see your history.
Back up [worker data](backup-restore.md#the-workers-data) and
[node identities](backup.md) separately.

## Update

Read the [upgrade notes](upgrading.md) and take a backup. Use the new
checkout with the same release name, namespace and values file. Keep the
Secret and claim settings unchanged. Helm reads the existing keys from the
cluster during upgrade. Offline template renders generate fresh keys, so
use Helm directly for upgrades.

```sh
helm upgrade club ./charts/cashpilot -n club -f club.yaml --wait
kubectl -n club rollout status deployment/cashpilot-club
```

The Recreate strategy stops the old pod first. Expect a short outage.
Keep one replica and never share the claim with a second server.
Check that `GET /api/health` returns HTTP 200. Update the Docker workers
to match the server and check **Fleet** again.

## Uninstall

```sh
helm uninstall club -n club --wait
```

Helm removes the server, Service and Ingress. It keeps the claim and Secret
(both named `cashpilot-club` by default). Helm also leaves any resources you
supplied in place. To use the retained data again, set
`persistence.existingClaim` and `existingSecret` to the retained names and
install again.

Deleting the namespace also deletes the claim and Secret. Depending on the
volume's reclaim policy, deleting the claim can erase the underlying storage.
Verify your backup before removing either resource.
