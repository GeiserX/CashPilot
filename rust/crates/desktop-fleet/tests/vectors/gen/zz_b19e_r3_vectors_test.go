// Generator for the B19e round 3 Go parity vectors.
//
// This file is NOT built by cargo. It runs inside a CashPilot-Desktop checkout
// (25918aa) as internal/zzvectors/zz_b19e_r3_vectors_test.go:
//
//	CP_REPO=<CashPilot repo root> CP_OUT=<dir> go test ./internal/zzvectors/ -run TestB19eR3Vectors -count=1
//
// It loads the REAL catalog with catalog.Load() from CP_REPO (cwd = CP_REPO, so
// locateServicesDir finds CP_REPO/services), never os.DirFS / LoadEmbedded, which
// silently falls back to Go's embedded copy. Every expected value in the JSON it
// writes comes from Go code: workerapi.BuildDeploySpec, DeviceName,
// DeployTimeout, CommandTimeout, KeepsIdentity, PerDeviceKeys,
// runtime.ArchFamily / ImageForArch, services.ValidateImage and the miners
// package (ParseTargets, ParseAxeOS, ParseCGMiner, SanitizeRow, SanitizeSnapshot).
package zzvectors

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	goruntime "runtime"
	"sort"
	"testing"
	"time"

	"github.com/GeiserX/CashPilot-Desktop/internal/catalog"
	"github.com/GeiserX/CashPilot-Desktop/internal/miners"
	"github.com/GeiserX/CashPilot-Desktop/internal/runtime"
	"github.com/GeiserX/CashPilot-Desktop/internal/services"
	"github.com/GeiserX/CashPilot-Desktop/internal/upstream"
	"github.com/GeiserX/CashPilot-Desktop/internal/workerapi"
)

type specCase struct {
	Name          string                     `json:"name"`
	Slug          string                     `json:"slug"`
	Typed         map[string]string          `json:"typed"`
	Stored        map[string]string          `json:"stored"`
	LocalHostname string                     `json:"local_hostname"`
	Prefix        string                     `json:"prefix"`
	ClientID      string                     `json:"client_id"`
	WorkerID      int64                      `json:"worker_id"`
	WorkerArch    string                     `json:"worker_arch"`
	Features      []string                   `json:"features"`
	GPUGrants     map[string]json.RawMessage `json:"gpu_grants"`
	CustomImage   string                     `json:"custom_image"`
	// SHA-256 of services/<category>/<slug>.yml when this row was made. The Rust test
	// checks a row only while the service file is unchanged, so a catalog edit does
	// not break it.
	Source string `json:"source_sha256"`
	// Outputs.
	DeviceName string          `json:"device_name"`
	Spec       json.RawMessage `json:"spec"`
	Error      string          `json:"error"`
}

func mustJSON(t *testing.T, v any) json.RawMessage {
	t.Helper()
	raw, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

// sourceHash is the SHA-256 of the service's YAML file under services/ (cwd is CP_REPO),
// with LF line ends.
func sourceHash(t *testing.T, slug string) string {
	t.Helper()
	matches, err := filepath.Glob(filepath.Join("services", "*", slug+".yml"))
	if err != nil || len(matches) != 1 {
		t.Fatalf("%s: want one services/*/%s.yml, got %v (%v)", slug, slug, matches, err)
	}
	raw, err := os.ReadFile(matches[0])
	if err != nil {
		t.Fatal(err)
	}
	// LF line ends, so a Windows checkout (CRLF) hashes the same.
	sum := sha256.Sum256(bytes.ReplaceAll(raw, []byte("\r\n"), []byte("\n")))
	return hex.EncodeToString(sum[:])
}

func runSpec(t *testing.T, cat *catalog.Catalog, c specCase) specCase {
	svc, ok := cat.Get(c.Slug)
	if !ok {
		t.Fatalf("%s: slug %q not in the real catalog", c.Name, c.Slug)
	}
	c.Source = sourceHash(t, c.Slug)
	c.DeviceName = workerapi.DeviceName(c.Prefix, c.ClientID, c.WorkerID)
	spec, err := workerapi.BuildDeploySpec(svc, workerapi.SpecInput{
		Typed: c.Typed, Stored: c.Stored, LocalHostname: c.LocalHostname,
		DeviceName: c.DeviceName, WorkerArch: c.WorkerArch, WorkerFeatures: c.Features,
		WorkerGPUGrants: c.GPUGrants, CustomImage: c.CustomImage,
	})
	if err != nil {
		c.Error = err.Error()
	} else {
		c.Spec = mustJSON(t, spec)
	}
	return c
}

func TestB19eR3Vectors(t *testing.T) {
	repo, out := os.Getenv("CP_REPO"), os.Getenv("CP_OUT")
	if repo == "" || out == "" {
		t.Skip("CP_REPO and CP_OUT not set")
	}
	if err := os.Chdir(repo); err != nil {
		t.Fatal(err)
	}
	if st, err := os.Stat(filepath.Join(repo, "services")); err != nil || !st.IsDir() {
		t.Fatalf("no services dir under %s", repo)
	}
	cat, err := catalog.Load()
	if err != nil {
		t.Fatal(err)
	}
	all := cat.List()
	if len(all) < 50 {
		t.Fatalf("catalog has only %d services: not the real one", len(all))
	}
	grants := catalog.GPUGrants(all)
	grantRaw := map[string]json.RawMessage{}
	for slug, g := range grants {
		grantRaw[slug] = mustJSON(t, g)
	}
	raw := func(s string) json.RawMessage { return json.RawMessage(s) }

	cases := []specCase{
		{Name: "tm_aarch64_prefilled_device", Slug: "traffmonetizer", Typed: map[string]string{"TRAFFMONETIZER_TOKEN": "tok-123", "TRAFFMONETIZER_DEVICE_NAME": "cashpilot-my-mac"}, LocalHostname: "my-mac", Prefix: "cashpilot", ClientID: "client-abc", WorkerID: 7, WorkerArch: "aarch64"},
		{Name: "tm_armv7l", Slug: "traffmonetizer", Typed: map[string]string{"TRAFFMONETIZER_TOKEN": "tok-123"}, LocalHostname: "my-mac", Prefix: "cashpilot", ClientID: "client-abc", WorkerID: 7, WorkerArch: "armv7l"},
		{Name: "tm_unknown_arch", Slug: "traffmonetizer", Typed: map[string]string{"TRAFFMONETIZER_TOKEN": "tok-123"}, Prefix: "cashpilot", WorkerID: 3, WorkerArch: "riscv64"},
		{Name: "tm_desktop_fallback_prefill", Slug: "traffmonetizer", Typed: map[string]string{"TRAFFMONETIZER_TOKEN": "t", "TRAFFMONETIZER_DEVICE_NAME": "cashpilot-desktop"}, LocalHostname: "", Prefix: "a--b", ClientID: "c1", WorkerID: 1, WorkerArch: "ARM64"},
		{Name: "tm_owner_device_name_custom_prefix", Slug: "traffmonetizer", Typed: map[string]string{"TRAFFMONETIZER_TOKEN": "tok", "TRAFFMONETIZER_DEVICE_NAME": "  my-own-name  "}, LocalHostname: "my-mac", Prefix: "My Box!!", ClientID: "cid-9", WorkerID: 9, WorkerArch: "x86_64"},
		{Name: "tm_token_only_in_store", Slug: "traffmonetizer", Stored: map[string]string{"TRAFFMONETIZER_TOKEN": " stored-tok "}, LocalHostname: "my-mac", Prefix: "cashpilot", ClientID: "client-abc", WorkerID: 7, WorkerArch: "amd64"},
		{Name: "honeygain_stored_only", Slug: "honeygain", Stored: map[string]string{"HONEYGAIN_EMAIL": "a@b.c", "HONEYGAIN_PASSWORD": "pw-stored-1"}, LocalHostname: "host1", Prefix: "cashpilot", ClientID: "w1", WorkerID: 2, WorkerArch: "x86_64"},
		{Name: "honeygain_missing", Slug: "honeygain", Prefix: "cashpilot", ClientID: "w1", WorkerID: 2, WorkerArch: "x86_64"},
		{Name: "honeygain_typed_wins_undeclared_dropped", Slug: "honeygain", Typed: map[string]string{"HONEYGAIN_EMAIL": "typed@b.c", "HONEYGAIN_PASSWORD": "pw-typed-1", "EXTRA_UNDECLARED": "x", "HONEYGAIN_DEVICE_NAME": "   "}, Stored: map[string]string{"HONEYGAIN_EMAIL": "stored@b.c", "OTHER": "y"}, LocalHostname: "host1", Prefix: "cashpilot", ClientID: "w1", WorkerID: 2, WorkerArch: "x86_64"},
		{Name: "mysterium_worker_too_old", Slug: "mysterium", Prefix: "cashpilot", ClientID: "w2", WorkerID: 4, WorkerArch: "x86_64"},
		{Name: "mysterium_fence_ok", Slug: "mysterium", Typed: map[string]string{"UI_ADDRESS": "127.0.0.1,192.168.1.5,localhost"}, Prefix: "cashpilot", ClientID: "w2", WorkerID: 4, WorkerArch: "x86_64", Features: []string{"miner_read", "fence_gated"}},
		{Name: "mysterium_fence_default_ui", Slug: "mysterium", Typed: map[string]string{"UI_ADDRESS": "", "UDP_PORTS": "23000:23002"}, Prefix: "cashpilot", ClientID: "w2", WorkerID: 4, WorkerArch: "x86_64", Features: []string{"fence_gated"}},
		{Name: "mysterium_invalid_pattern", Slug: "mysterium", Typed: map[string]string{"UI_ADDRESS": "300.1.1.1", "UDP_PORTS": "23010:23000"}, Prefix: "cashpilot", ClientID: "w2", WorkerID: 4, WorkerArch: "x86_64", Features: []string{"fence_gated"}},
		{Name: "mysterium_custom_image", Slug: "mysterium", Prefix: "cashpilot", ClientID: "w2", WorkerID: 4, WorkerArch: "x86_64", Features: []string{"fence_gated"}, CustomImage: "me/myst:1"},
		{Name: "mysterium_udp_too_wide", Slug: "mysterium", Typed: map[string]string{"UDP_PORTS": "20000:20400"}, Prefix: "cashpilot", ClientID: "w2", WorkerID: 4, WorkerArch: "x86_64", Features: []string{"fence_gated"}},
		{Name: "onocoy_serial", Slug: "onocoy", Typed: map[string]string{"SERIAL_DEVICE": " /dev/ttyUSB1 ", "ONOCOY_USERNAME": "u", "ONOCOY_PASSWORD": "p"}, Prefix: "cashpilot", ClientID: "w3", WorkerID: 5, WorkerArch: "aarch64"},
		{Name: "onocoy_bad_serial", Slug: "onocoy", Typed: map[string]string{"SERIAL_DEVICE": "/dev/sda", "ONOCOY_USERNAME": "u", "ONOCOY_PASSWORD": "p"}, Prefix: "cashpilot", ClientID: "w3", WorkerID: 5, WorkerArch: "aarch64"},
		{Name: "storj_ports_moved_mounts", Slug: "storj", Typed: map[string]string{"WALLET": "0x0000000000000000000000000000000000000001", "EMAIL": "a@b.c", "ADDRESS": "node.example.com:28967", "IDENTITY_DIR": "/srv/id", "STORAGE_DIR": "/srv/data"}, Stored: map[string]string{"STORAGE": "2TB"}, Prefix: "cashpilot", ClientID: "w4", WorkerID: 6, WorkerArch: "x86_64"},
		{Name: "swarm_bee_address_port", Slug: "swarm-bee", Typed: map[string]string{"BEE_BLOCKCHAIN_RPC_ENDPOINT": "https://rpc.example", "BEE_PASSWORD": "pw"}, Prefix: "cashpilot", ClientID: "w5", WorkerID: 8, WorkerArch: "x86_64"},
		{Name: "gpu_grant_match", Slug: "kryptex-etc", Typed: map[string]string{"KRYPTEX_EMAIL": "a@b.co", "WORKER_NAME": "rig1"}, Prefix: "cashpilot", ClientID: "g1", WorkerID: 10, WorkerArch: "x86_64", GPUGrants: map[string]json.RawMessage{"kryptex-etc": grantRaw["kryptex-etc"]}},
		{Name: "gpu_grant_mismatch", Slug: "kryptex-etc", Typed: map[string]string{"KRYPTEX_EMAIL": "a@b.co", "WORKER_NAME": "rig1"}, Prefix: "cashpilot", ClientID: "g1", WorkerID: 10, WorkerArch: "x86_64", GPUGrants: map[string]json.RawMessage{"kryptex-etc": raw(`{"vendor":"amd","count":1,"rocm":false}`)}},
		{Name: "gpu_grant_missing", Slug: "kryptex-etc", Typed: map[string]string{"KRYPTEX_EMAIL": "a@b.co", "WORKER_NAME": "rig1"}, Prefix: "cashpilot", ClientID: "g1", WorkerID: 10, WorkerArch: "x86_64"},
		{Name: "gpu_grant_null", Slug: "kryptex-etc", Typed: map[string]string{"KRYPTEX_EMAIL": "a@b.co", "WORKER_NAME": "rig1"}, Prefix: "cashpilot", ClientID: "g1", WorkerID: 10, WorkerArch: "x86_64", GPUGrants: map[string]json.RawMessage{"kryptex-etc": raw(`null`)}},
		{Name: "gpu_custom_image", Slug: "kryptex-etc", Typed: map[string]string{"KRYPTEX_EMAIL": "a@b.co", "WORKER_NAME": "rig1"}, Prefix: "cashpilot", ClientID: "g1", WorkerID: 10, WorkerArch: "x86_64", CustomImage: "me/miner:1"},
		{Name: "no_image_earncc", Slug: "earncc", Prefix: "cashpilot", ClientID: "r0", WorkerID: 15, WorkerArch: "x86_64"},
		{Name: "retired_iproyal", Slug: "iproyal", Prefix: "cashpilot", ClientID: "r1", WorkerID: 11, WorkerArch: "x86_64"},
		{Name: "wallet_seed_sia", Slug: "sia-hostd", Prefix: "cashpilot", ClientID: "s1", WorkerID: 12, WorkerArch: "x86_64"},
		{Name: "proxyrack_per_device", Slug: "proxyrack", Typed: map[string]string{"UUID": "abc"}, Prefix: "cashpilot", ClientID: "p1", WorkerID: 13, WorkerArch: "x86_64"},
		{Name: "earnapp_pattern", Slug: "earnapp", Typed: map[string]string{"EARNAPP_UUID": "not-valid"}, Prefix: "cashpilot", ClientID: "e1", WorkerID: 14, WorkerArch: "x86_64"},
	}
	var specs []specCase
	for _, c := range cases {
		specs = append(specs, runSpec(t, cat, c))
	}

	// Every real catalog entry, twice: with nothing typed, and with every declared
	// key typed "v". Features and grants a current worker would report.
	type sweepRow struct {
		Slug          string          `json:"slug"`
		Source        string          `json:"source_sha256"`
		KeepsIdentity bool            `json:"keeps_identity"`
		PerDeviceKeys []string        `json:"per_device_keys"`
		StopTimeout   int             `json:"stop_timeout"`
		FenceGated    bool            `json:"fence_gated"`
		DeviceName    string          `json:"device_name"`
		EmptySpec     json.RawMessage `json:"empty_spec"`
		EmptyError    string          `json:"empty_error"`
		FilledSpec    json.RawMessage `json:"filled_spec"`
		FilledError   string          `json:"filled_error"`
	}
	var sweep []sweepRow
	slugs := make([]string, 0, len(all))
	for _, s := range all {
		slugs = append(slugs, s.Slug)
	}
	sort.Strings(slugs)
	for _, slug := range slugs {
		svc, _ := cat.Get(slug)
		row := sweepRow{Slug: slug, Source: sourceHash(t, slug), KeepsIdentity: workerapi.KeepsIdentity(svc), PerDeviceKeys: workerapi.PerDeviceKeys(svc), StopTimeout: svc.Docker.StopTimeout, FenceGated: svc.Docker.FenceGated}
		in := workerapi.SpecInput{LocalHostname: "lead-host", DeviceName: workerapi.DeviceName("cashpilot", "sweep-"+slug, 1), WorkerArch: "x86_64", WorkerFeatures: []string{"fence_gated"}, WorkerGPUGrants: grantRaw}
		row.DeviceName = in.DeviceName
		if spec, err := workerapi.BuildDeploySpec(svc, in); err != nil {
			row.EmptyError = err.Error()
		} else {
			row.EmptySpec = mustJSON(t, spec)
		}
		typed := map[string]string{}
		for _, v := range svc.Docker.Env {
			typed[v.Key] = "v"
		}
		in.Typed = typed
		in.WorkerArch = "aarch64"
		if spec, err := workerapi.BuildDeploySpec(svc, in); err != nil {
			row.FilledError = err.Error()
		} else {
			row.FilledSpec = mustJSON(t, spec)
		}
		sweep = append(sweep, row)
	}

	type nameRow struct {
		Prefix, ClientID string
		WorkerID         int64
		Name             string
	}
	var names []nameRow
	for _, p := range []string{"cashpilot", "a--b", "My Box!!", "", "---", "ÜberHost_01", "x123456789012345678901234567890-yz", "abcdefghijklmnopqrstuvwxyz0123456789"} {
		for _, id := range []string{"", "client-abc"} {
			names = append(names, nameRow{p, id, 42, workerapi.DeviceName(p, id, 42)})
		}
	}

	type archRow struct {
		Machine, Family, Image string
	}
	tm, _ := cat.Get("traffmonetizer")
	var arches []archRow
	for _, m := range []string{"x86_64", "X86-64", "amd64", "aarch64", "arm64", "arm64-v8a", "armv8l", "armv7l", "armv6l", "armv5l", "armhf", "armeabi-v7a", "arm", " AARCH64 ", "i386", "riscv64", ""} {
		arches = append(arches, archRow{m, runtime.ArchFamily(m), runtime.ImageForArch(tm.Docker, m)})
	}

	type imageRow struct {
		Image string
		OK    bool
	}
	var images []imageRow
	long := "a/" + string(make([]byte, 0))
	for i := 0; i < 260; i++ {
		long += "b"
	}
	for _, img := range []string{"", "  ", "nginx", "nginx:1.25", "ghcr.io/me/app:v1", "localhost:5000/a/b:c", "me/app@sha256:" + "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "Me/App", "-rm", "a b", "me/app:", "me//app", "me/app:tag@sha256:short", "registry.example.com:99999/x", "a__b", "a___b", "a--b", "a.-b", long} {
		images = append(images, imageRow{img, services.ValidateImage(img) == nil})
	}

	type timeoutRow struct {
		Stop       int
		Fence      bool
		DeploySecs float64
		Command    map[string]float64
	}
	var timeouts []timeoutRow
	for _, stop := range []int{-5, 0, 10, 30, 300} {
		for _, fence := range []bool{false, true} {
			row := timeoutRow{Stop: stop, Fence: fence, DeploySecs: workerapi.DeployTimeout(stop).Seconds(), Command: map[string]float64{}}
			for _, cmd := range []string{"stop", "start", "restart", "remove"} {
				row.Command[cmd] = workerapi.CommandTimeout(cmd, stop, fence).Seconds()
			}
			timeouts = append(timeouts, row)
		}
	}

	write := func(name string, v any) {
		raw, err := json.MarshalIndent(v, "", "  ")
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(out, name), append(raw, '\n'), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	write("go_deploy_spec_cases.json", specs)
	write("go_deploy_spec_sweep.json", sweep)
	write("go_gpu_grants.json", grantRaw)
	write("go_device_names.json", names)
	write("go_arch.json", arches)
	write("go_validate_image.json", images)
	write("go_timeouts.json", timeouts)

	writeMiners(t, write)
	writeHeartbeat(t, write)
}

// writeHeartbeat marshals upstream.Payload (internal/upstream/upstream.go:50-153) for a
// minimal Desktop and a full one, and records this host's runtime.GOOS/GOARCH.
func writeHeartbeat(t *testing.T, write func(string, any)) {
	rx, cpu, listed := uint64(4200), 1.5, true
	minimal := upstream.Payload{
		Name: "my-mac", ClientID: "cid-1", Containers: []upstream.Container{}, Apps: []upstream.Item{},
		SystemInfo: upstream.SystemInfo{OS: "darwin", Arch: "arm64", Hostname: "my-mac", DeviceType: "desktop"},
	}
	at := "2026-12-17T10:00:00+00:00"
	full := upstream.Payload{
		Name: "my-mac", URL: "http://192.168.1.5:8086", ClientID: "cid-1",
		Containers: []upstream.Container{
			{Slug: "honeygain", Status: "running", ContainerID: "aaaaaaaaaaaa", Instance: 1, CPUPercent: &cpu, NetRxBytes: &rx},
			{Slug: "earnapp", Instance: 2},
		},
		Apps: []upstream.Item{},
		SystemInfo: upstream.SystemInfo{
			OS: "windows", Arch: "amd64", Hostname: "my-mac", DeviceType: "desktop", Version: "2.4.0",
			EgressIP: "1.1.1.1", ContainersListed: &listed,
			Proxied:       []upstream.Proxied{{Slug: "repocket", Name: "Repocket", Status: "running", NetTxBytes: &rx, ExitIP: "2.2.2.2"}},
			GPUGrants:     map[string]catalog.GPUSpec{"salad": {Vendor: "nvidia", Count: 1}},
			EarnerSecrets: "env", Features: []string{"miner_read"},
			Miners: &miners.Snapshot{ReadAt: &at, Errors: []string{}, Devices: []miners.Device{}},
		},
	}
	type hostRow struct{ GOOS, GOARCH string }
	write("go_heartbeat.json", map[string]any{
		"minimal": minimal, "full": full,
		"host": hostRow{goruntime.GOOS, goruntime.GOARCH},
	})
}

func writeMiners(t *testing.T, write func(string, any)) {
	type targetRow struct {
		Input   string
		Targets []miners.Target
		Errors  []string
	}
	var targets []targetRow
	for _, in := range []string{
		"",
		"   ",
		"axeos://192.168.1.50",
		"axeos://192.168.1.50, cgminer://10.0.0.7:4029 ,axeos://192.168.1.50",
		"AXEOS://192.168.1.50:80",
		"axeos://8.8.8.8",
		"cgminer://[fd00::1]:4028,cgminer://[::ffff:192.168.1.9]",
		"axeos://user:pw@192.168.1.5,axeos://miner.lan",
		"axeos://192.168.1.5/path,ftp://192.168.1.5,,axeos://[fd00:ec2::254]",
		"axeos://Miner-1.LAN.,axeos://-bad.lan,axeos://192.168.1.5?x=1",
		"\x1caxeos://192.168.1.6\x1f",
	} {
		ts, errs := miners.ParseTargets(in)
		targets = append(targets, targetRow{in, ts, errs})
	}

	axeInfo := map[string]any{
		"hashRate": 480.5, "hashRate_1m": 501.25, "hashRate_1h": 495, "power": 14.2, "temp": 55.5, "vrTemp": 61,
		"bestDiff": "4.29G", "bestSessionDiff": "12.5M", "uptimeSeconds": 3600, "ASICModel": "BM1366", "version": "v2.4.1",
		"stratumURL": "public-pool.io", "stratumPort": 21496, "stratumUser": "bc1qxyz.bitaxe", "hostname": "bitaxe",
		"isUsingFallbackStratum": 0, "fallbackStratumURL": "stratum+tcp://backup.pool:3333/path", "fallbackStratumPort": 1, "fallbackStratumUser": "fb.user",
	}
	axeFallback := map[string]any{}
	for k, v := range axeInfo {
		axeFallback[k] = v
	}
	axeFallback["isUsingFallbackStratum"] = true
	delete(axeFallback, "hashRate_1m")
	axeFallback["bestDiff"] = "999E"
	summary := map[string]any{
		"STATUS":  []any{map[string]any{"STATUS": "S", "Description": "cgminer 4.11.1"}},
		"SUMMARY": []any{map[string]any{"MHS 1m": 13500000.0, "MHS av": 13400000.0, "Power": 3250, "Temperature": 71.5, "Best Share": 123456789, "Elapsed": 86400}},
	}
	summaryGHS := map[string]any{
		"STATUS":  []any{map[string]any{"Description": "bmminer 1.0"}},
		"SUMMARY": []any{map[string]any{"GHS 5s": "x", "MHS 5s": -1, "GHS av": 90000.5, "Elapsed": 12.5}},
	}
	pools1 := map[string]any{"POOLS": []any{
		map[string]any{"URL": "stratum+tcp://pool.example:3333", "User": "acct.worker", "Stratum Active": true},
		map[string]any{"URL": "stratum+tcp://other:3333", "User": "x", "Stratum Active": false},
	}}
	pools2 := map[string]any{"POOLS": []any{
		map[string]any{"URL": "stratum+tcp://a:1", "User": "a", "Stratum Active": true},
		map[string]any{"URL": "stratum+tcp://b:2", "User": "b", "Stratum Active": true},
	}}
	poolsUser := map[string]any{"POOLS": []any{
		map[string]any{"URL": "stratum+tcp://u:p@pool:3333", "User": "acct", "Stratum Active": true},
	}}
	// Round-trip each map through JSON so numbers reach the parsers as the decoder
	// gives them (json.Number), exactly as a real read does.
	viaJSON := func(m map[string]any) map[string]any {
		raw, _ := json.Marshal(m)
		dec := json.NewDecoder(bytes.NewReader(raw))
		dec.UseNumber()
		var obj map[string]any
		if err := dec.Decode(&obj); err != nil {
			t.Fatal(err)
		}
		return obj
	}
	type parseRow struct {
		Name    string
		Input   json.RawMessage
		Pools   json.RawMessage
		Figures map[string]any
		Row     *miners.Device
	}
	stamp := "2026-12-17T10:00:00+00:00"
	row := func(target, protocol string, figures map[string]any) *miners.Device {
		r := map[string]any{"target": target, "protocol": protocol, "ok": true, "read_at": stamp}
		for k, v := range figures {
			r[k] = v
		}
		return miners.SanitizeRow(r)
	}
	var parses []parseRow
	add := func(name, proto string, info, pools map[string]any) {
		var figs map[string]any
		in := viaJSON(info)
		var p map[string]any
		var praw json.RawMessage
		if pools != nil {
			p = viaJSON(pools)
			praw, _ = json.Marshal(pools)
		}
		if proto == "axeos" {
			figs = miners.ParseAxeOS(in)
		} else {
			figs = miners.ParseCGMiner(in, p)
		}
		iraw, _ := json.Marshal(info)
		parses = append(parses, parseRow{name, iraw, praw, figs, row(proto+"://192.168.1.50", proto, figs)})
	}
	add("axeos_primary", "axeos", axeInfo, nil)
	add("axeos_fallback", "axeos", axeFallback, nil)
	add("axeos_empty", "axeos", map[string]any{"hostname": "x"}, nil)
	add("cgminer_mhs_one_pool", "cgminer", summary, pools1)
	add("cgminer_ghs_two_pools", "cgminer", summaryGHS, pools2)
	add("cgminer_pool_with_user", "cgminer", summary, poolsUser)
	add("cgminer_no_pools", "cgminer", summary, nil)

	type snapRow struct {
		Name   string
		Input  string
		Output *miners.Snapshot
	}
	var snaps []snapRow
	for _, c := range []struct{ name, in string }{
		{"rust_r2_shape", `{"read_at":"2026-12-17T10:00:00Z","devices":[{"url":"axeos://192.168.1.50","protocol":"axeos","model":"BM1366","online":true,"hashrate_ghs":500,"power_watts":14,"temp_c":50}],"errors":[]}`},
		{"go_shape_full", `{"read_at":"2026-12-17T10:00:00.123456+00:00","errors":["Miner entry 2: expected axeos://host[:port] or cgminer://host[:port]",""," x\u0007","` + string(make([]byte, 0)) + `ok"],"devices":[{"target":"axeos://192.168.1.50","protocol":"axeos","ok":true,"error":null,"read_at":"2026-12-17T10:00:00Z","hashrate_ghs":501.25,"hashrate_avg_ghs":495,"watts":14.2,"temp_c":55.5,"vr_temp_c":61,"best_diff":4290000000,"best_session_diff":12500000,"uptime_s":3600,"model":"BM1366","firmware":"v2.4.1","pool_url":"stratum+tcp://public-pool.io:21496","pool_user":"bc1qxyz.bitaxe"},{"target":"axeos://192.168.1.50","protocol":"axeos","ok":true,"read_at":"2026-12-17T10:00:00Z","hashrate_ghs":1}]}`},
		{"failed_row_and_bounds", `{"read_at":null,"devices":[{"target":"cgminer://10.0.0.7:4029","protocol":"cgminer","ok":false,"error":"secret leaked here","read_at":"2026-12-17 10:00:00+02:00","hashrate_ghs":5},{"target":"axeos://192.168.1.51","protocol":"axeos","ok":true,"read_at":"2026-12-17T10:00:00Z","hashrate_ghs":1000001,"temp_c":-41,"watts":20000,"uptime_s":1.5},{"target":"axeos://192.168.1.52","protocol":"axeos","ok":true,"read_at":"2026-12-17T10:00:00Z","temp_c":150,"uptime_s":1000000001,"model":"\u0000bad","firmware":"  fw  ","pool_user":"u"},{"target":"axeos://8.8.8.8","protocol":"axeos","ok":true,"read_at":"2026-12-17T10:00:00Z","hashrate_ghs":1},{"target":"axeos://192.168.1.53","protocol":"cgminer","ok":true,"read_at":"2026-12-17T10:00:00Z","hashrate_ghs":1},{"target":"axeos://192.168.1.54","protocol":"axeos","ok":true,"read_at":"no","hashrate_ghs":1},{"target":"axeos://192.168.1.55","protocol":"axeos","ok":false,"error":"HTTP 503","read_at":"2026-12-17T10:00:00Z"},{"target":"axeos://192.168.1.56","protocol":"axeos","ok":true,"read_at":"2026-12-17T10:00:00Z"}]}`},
		{"not_object", `[1,2]`},
		{"bom_prefixed", "\xef\xbb\xbf{\"devices\":[]}"},
		{"trailing_garbage", `{"devices":[]} x`},
		{"devices_not_list", `{"devices":{"a":1},"errors":"x"}`},
	} {
		snaps = append(snaps, snapRow{c.name, c.in, miners.SanitizeSnapshot(json.RawMessage(c.in))})
	}

	type fmtRow struct {
		Unix  int64
		Nanos int
		Out   string
	}
	var fmts []fmtRow
	for _, c := range []struct {
		s int64
		n int
	}{{1765965600, 0}, {1765965600, 123456789}, {1765965600, 999}, {1765965600, 1000}} {
		fmts = append(fmts, fmtRow{c.s, c.n, miners.FormatTime(timeUnix(c.s, c.n))})
	}

	write("go_miner_targets.json", targets)
	write("go_miner_parse.json", parses)
	write("go_miner_snapshots.json", snaps)
	write("go_miner_time.json", fmts)
}

func timeUnix(s int64, n int) time.Time { return time.Unix(s, int64(n)) }
