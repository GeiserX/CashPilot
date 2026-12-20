# Go fixtures

These files are output of the Go CashPilot-Desktop code (commit 9aeb83bc), not
hand-written values. Regenerate them with a throwaway `cmd/` inside a
CashPilot-Desktop checkout, then delete it.

## go_shape_fingerprints.txt

Go `runtime.ShapeFingerprint` (`internal/runtime/container_drift.go:340-373`)
over this repo's `services/`, sorted with `LC_ALL=C sort`.

```go
cat, _ := catalog.LoadEmbedded(os.DirFS(os.Args[1]))
for _, s := range cat.List() {
	fmt.Printf("%s %s\n", s.Slug, runtime.ShapeFingerprint(s))
}
```

Pass the **repo root**, not `services/`. `catalog.LoadEmbedded`
(`internal/catalog/catalog.go:1035-1043`) reads `services/` under the given FS
and silently falls back to Go's own embedded catalog when it finds nothing, so
`DirFS(<repo>/services)` fingerprints Go's catalog instead of this one.

## go_copy_device_ids.txt

Go `copyDeviceID` (`internal/runtime/deviceid.go:27-44`), one line per vector:
`<id> <seed> <go output>`.

```go
for _, id := range ids {
	for _, seed := range []string{"2", "3", "p42"} {
		fmt.Printf("%s %s %s\n", id, seed, copyDeviceID(id, seed))
	}
}
```
