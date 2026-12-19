// Generator for the B19e round 6 Go parity vectors (join addresses and image names).
//
// This file is NOT built by cargo. It runs inside a CashPilot-Desktop checkout
// (25918aa) as internal/zzvectors/zz_b19e_r6_vectors_test.go:
//
//	CP_OUT=<dir> go test ./internal/zzvectors/ -run TestB19eR6Vectors -count=1
//
// Every value comes from Go itself:
//   - upstream.ParseJoin("", url, "k") (join.go:39-136): the address Go keeps for a
//     join, or that it refuses one. normalizeURL keeps the host's case and its port;
//   - services.ValidateImage for references with a registry port, a tag and a digest.
package zzvectors

import (
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"github.com/GeiserX/CashPilot-Desktop/internal/services"
	"github.com/GeiserX/CashPilot-Desktop/internal/upstream"
)

type r6JoinRow struct {
	In  string `json:"in"`
	URL string `json:"url"`
	OK  bool   `json:"ok"`
}

type r6ImageRow struct {
	Image string `json:"Image"`
	OK    bool   `json:"OK"`
}

func TestB19eR6Vectors(t *testing.T) {
	out := os.Getenv("CP_OUT")
	if out == "" {
		t.Skip("CP_OUT not set")
	}
	write := func(name string, v any) {
		b, err := json.MarshalIndent(v, "", "  ")
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(out, name), append(b, '\n'), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	var joins []r6JoinRow
	for _, in := range []string{
		"http://CASHBOX.local:8080",
		"CASHBOX.local:8080",
		"HTTP://Box.Example.com/",
		"https://cashpilot.example.com:443/",
		"http://192.168.1.10:80",
		"http://192.168.1.10:8080/club/",
		"http://[::1]:8080",
		"http://[FE80::1]:8080",
		"https://Box.Example.com/Path//",
		"  http://box:8080  ",
		"ftp://box",
		"http://box/?a=1",
		"http://box/#x",
		"http://u:p@box",
		"http://:8080",
	} {
		tgt, err := upstream.ParseJoin("", in, "k")
		joins = append(joins, r6JoinRow{In: in, URL: tgt.URL, OK: err == nil})
	}
	write("go_join_urls.json", joins)

	var images []r6ImageRow
	for _, img := range []string{
		"localhost:5000/me/app:v1@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
		"registry.example.com:443/team/app:1.2.3",
		"registry.example.com:443/team/app@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
		"ghcr.io/me/app:v1@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
		"me/app@sha256:0123",
		"me/app@sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
		"localhost:5000:6000/app",
		"localhost:/app",
	} {
		images = append(images, r6ImageRow{img, services.ValidateImage(img) == nil})
	}
	write("go_validate_image_r6.json", images)
}
