// Generator for the B19e round 4 Go parity vectors (N-1, N-3).
//
// This file is NOT built by cargo. It runs inside a CashPilot-Desktop checkout
// (25918aa) as internal/zzvectors/zz_b19e_r4_vectors_test.go:
//
//	CP_OUT=<dir> go test ./internal/zzvectors/ -run TestB19eR4Vectors -count=1
//
// Every expected value comes from Go code:
//   - otherProcessServes' body check (worker_api.go:309-316): a json.Decoder over
//     io.LimitReader(body, 4096) into struct{ID string `json:"id"`}, then
//     subtle.ConstantTimeCompare against the wanted identity. The lines are copied
//     verbatim, because otherProcessServes is a method of package main's App and
//     always dials workerAPIPort;
//   - upstream.Client.Send against an httptest server (internal/upstream/upstream.go:
//     385-402): which reply bodies of 1 MiB and more still decode, and the StatusError
//     body length Go keeps for a non-200 reply.
package zzvectors

import (
	"context"
	"crypto/subtle"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/GeiserX/CashPilot-Desktop/internal/upstream"
)

// goHealthAccepts is worker_api.go:309-316, verbatim apart from the reader.
func goHealthAccepts(r io.Reader, want string) bool {
	var body struct {
		ID string `json:"id"`
	}
	if json.NewDecoder(io.LimitReader(r, 4096)).Decode(&body) != nil {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(body.ID), []byte(want)) == 1
}

func TestB19eR4Vectors(t *testing.T) {
	out := os.Getenv("CP_OUT")
	if out == "" {
		t.Skip("CP_OUT not set")
	}
	const want = "5f2b0c1e9a7d4b3c8e6f0a1b2c3d4e5f"
	idObj := `{"id":"` + want + `"}`
	// pad returns a JSON object whose total length is n bytes, with the id first or last.
	pad := func(n int, idFirst bool) string {
		var fixed string
		if idFirst {
			fixed = `{"id":"` + want + `","pad":""}`
		} else {
			fixed = `{"pad":"","id":"` + want + `"}`
		}
		fill := strings.Repeat("a", n-len(fixed))
		if idFirst {
			return `{"id":"` + want + `","pad":"` + fill + `"}`
		}
		return `{"pad":"` + fill + `","id":"` + want + `"}`
	}
	type hcase struct {
		Name string `json:"name"`
		Body string `json:"body_b64"`
		OK   bool   `json:"accepted"`
	}
	bodies := []struct{ name, body string }{
		{"exact", idObj},
		{"leading_space", " \n\t" + idObj},
		{"trailing_garbage", idObj + "this is not json <html>"},
		{"two_values", idObj + `{"id":"other"}`},
		{"upper_key", `{"ID":"` + want + `"}`},
		{"mixed_key", `{"iD":"` + want + `","other":[1,2,{"x":null}]}`},
		{"escaped_key", `{"i\u0064":"` + want + `"}`},
		{"wrong_id", `{"id":"` + strings.ToUpper(want) + `"}`},
		{"id_space", `{"id":"` + want + ` "}`},
		{"id_number", `{"id":5}`},
		{"id_object", `{"id":{"a":1}}`},
		{"id_null", `{"id":null}`},
		{"id_null_after", `{"id":"` + want + `","id":null}`},
		{"dup_last_wins", `{"id":"other","id":"` + want + `"}`},
		{"dup_last_wrong", `{"id":"` + want + `","ID":"other"}`},
		{"bad_then_good", `{"id":5,"id":"` + want + `"}`},
		{"array", `[` + idObj + `]`},
		{"null", `null`},
		{"string", `"` + want + `"`},
		{"empty", ``},
		{"unterminated", `{"id":"` + want + `"`},
		{"invalid_utf8_elsewhere", "{\"x\":\"\xff\xfe\",\"id\":\"" + want + "\"}"},
		{"id_first_4096", pad(4096, true)},
		{"id_last_4096", pad(4096, false)},
		{"id_first_4097", pad(4097, true)},
		{"id_last_4097", pad(4097, false)},
		{"id_first_8000", pad(8000, true)},
		{"no_id", `{"status":"ok"}`},
	}
	var cases []hcase
	for _, b := range bodies {
		cases = append(cases, hcase{b.name, base64.StdEncoding.EncodeToString([]byte(b.body)), goHealthAccepts(strings.NewReader(b.body), want)})
	}

	// Heartbeat reply bodies: a valid JSON reply of exactly n bytes, padded inside a
	// string field, so a cut anywhere leaves invalid JSON.
	type hb struct {
		Name    string `json:"name"`
		Status  int    `json:"status"`
		Size    int    `json:"size"`
		Decoded bool   `json:"decoded"`
		ErrBody int    `json:"error_body_len"`
	}
	reply := func(n int) string {
		const head, tail = `{"status":"ok","worker_id":7,"pad":"`, `"}`
		return head + strings.Repeat("a", n-len(head)-len(tail)) + tail
	}
	var beats []hb
	for _, c := range []struct {
		name   string
		status int
		size   int
	}{
		{"ok_small", 200, 64},
		{"ok_1mib", 200, 1 << 20},
		{"ok_1mib_plus_1", 200, 1<<20 + 1},
		{"ok_3mib", 200, 3 << 20},
		{"status_500_3mib", 500, 3 << 20},
		{"status_401_3mib", 401, 3 << 20},
	} {
		body := reply(c.size)
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.WriteHeader(c.status)
			_, _ = io.WriteString(w, body)
		}))
		cl := &upstream.Client{HTTP: srv.Client()}
		resp, err := cl.Send(context.Background(), srv.URL, "token", upstream.Payload{})
		srv.Close()
		row := hb{Name: c.name, Status: c.status, Size: c.size, Decoded: err == nil && resp != nil}
		var se *upstream.StatusError
		if errors.As(err, &se) {
			row.ErrBody = len(se.Body)
		}
		beats = append(beats, row)
	}

	raw, err := json.MarshalIndent(map[string]any{
		"want":      want,
		"health":    cases,
		"heartbeat": beats,
	}, "", "  ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(out, "go_r4_limits.json"), append(raw, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
