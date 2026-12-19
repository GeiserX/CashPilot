// Generator for the B19e round 3b Go parity vectors (m-b).
//
// This file is NOT built by cargo. It runs inside a CashPilot-Desktop checkout
// (25918aa) as internal/zzvectors/zz_b19e_r3b_vectors_test.go:
//
//	CP_OUT=<dir> go test ./internal/zzvectors/ -run TestB19eR3bVectors -count=1
//
// Every expected value comes from Go code:
//   - i18n.TL for the four syncWorkerAPI problem texts (worker_api.go:189-199,233),
//     with workerAPIPort passed as an int (8086), as worker_api.go:233 does;
//   - net.Listen on an address already in use, the error syncWorkerAPI puts in
//     go.app.commands.listenFailed's {error} (worker_api.go:228).
package zzvectors

import (
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/GeiserX/CashPilot-Desktop/internal/i18n"
)

func TestB19eR3bVectors(t *testing.T) {
	out := os.Getenv("CP_OUT")
	if out == "" {
		t.Skip("CP_OUT not set")
	}
	const listenErr = "listen tcp 192.168.1.5:8086: bind: address already in use"
	texts := map[string]map[string]string{}
	for _, loc := range i18n.Locales {
		texts[loc] = map[string]string{
			"firewallUnknown": i18n.TL(loc, "go.app.commands.firewallUnknown"),
			"firewallWaiting": i18n.TL(loc, "go.app.commands.firewallWaiting"),
			"noAddress":       i18n.TL(loc, "go.app.commands.noAddress"),
			"listenFailed":    i18n.TL(loc, "go.app.commands.listenFailed", "port", 8086, "error", listenErr),
		}
	}

	first, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer first.Close()
	addr := first.Addr().String()
	_, err = net.Listen("tcp", addr)
	if err == nil {
		t.Fatal("second listen on the same address succeeded")
	}
	prefix := "listen tcp " + addr + ": "
	if !strings.HasPrefix(err.Error(), prefix) {
		t.Fatalf("unexpected listen error shape: %q", err.Error())
	}

	doc := map[string]any{
		"port":             8086,
		"listen_error":     listenErr,
		"texts":            texts,
		"addr_in_use_tail": strings.TrimPrefix(err.Error(), prefix),
	}
	raw, err := json.MarshalIndent(doc, "", "  ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(out, "go_worker_api_sync.json"), append(raw, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
