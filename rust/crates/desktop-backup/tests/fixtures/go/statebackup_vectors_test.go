// Go fixed vectors for cashpilot-desktop-backup (B19h), from CashPilot-Desktop
// 9aeb83bc internal/statebackup. Run with tests/fixtures/generate_go_vectors.sh: it
// adds this file to that package through `go test -overlay`, so the Go tree is never
// edited. The passphrase and the recipient key are derived at run time on both sides,
// so the fixture holds no secret.
package statebackup

import (
	"archive/tar"
	"bytes"
	"crypto/ecdh"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"sort"
	"strings"
	"testing"
	"time"
)

type vEntry struct {
	Name     string `json:"name"`
	Kind     string `json:"kind"`
	Mode     int64  `json:"mode"`
	UID      int    `json:"uid"`
	GID      int    `json:"gid"`
	MTime    int64  `json:"mtime"`
	Linkname string `json:"linkname"`
	Data     string `json:"data"`
}

type vSplit struct {
	Name    string              `json:"name"`
	Payload string              `json:"payload"`
	Err     string              `json:"err,omitempty"`
	Out     map[string][]vEntry `json:"out,omitempty"`
}

func entriesOf(t *testing.T, archive []byte) []vEntry {
	var out []vEntry
	tr := tar.NewReader(bytes.NewReader(archive))
	for {
		h, err := tr.Next()
		if errors.Is(err, io.EOF) {
			return out
		}
		if err != nil {
			t.Fatal(err)
		}
		data, _ := io.ReadAll(tr)
		out = append(out, vEntry{h.Name, string(rune(h.Typeflag)), h.Mode, h.Uid, h.Gid, h.ModTime.Unix(), h.Linkname, base64.StdEncoding.EncodeToString(data)})
	}
}

func concat(parts ...[]byte) []byte { return bytes.Join(parts, nil) }

func TestB19hVectors(t *testing.T) {
	outPath := os.Getenv("B19H_VECTORS_OUT")
	if outPath == "" {
		t.Skip("B19H_VECTORS_OUT not set")
	}
	big := int64(100 << 20)
	var keep bytes.Buffer
	{
		long := "node/" + strings.Repeat("k", 150)
		w := tar.NewWriter(&keep)
		for _, h := range []*tar.Header{
			{Name: "node/", Typeflag: tar.TypeDir, Mode: 0o1777, Uid: 100, Gid: 101, Uname: "root", Gname: "wheel", ModTime: time.Unix(1767225600, 0)},
			{Name: long, Typeflag: tar.TypeReg, Mode: 0o6755, Uid: 100, Gid: 101, Size: 1, ModTime: time.Unix(1767225600, 750_000_000), Format: tar.FormatPAX},
		} {
			_ = w.WriteHeader(h)
			if h.Size > 0 {
				_, _ = w.Write([]byte("x"))
			}
		}
		_ = w.Close()
	}
	var sizeCap, overflow bytes.Buffer
	{
		w := tar.NewWriter(&sizeCap)
		_ = w.WriteHeader(&tar.Header{Name: "node/big", Typeflag: tar.TypeReg, Size: MaxArchiveBytes + 1, Mode: 0o644})
		w2 := tar.NewWriter(&overflow)
		_ = w2.WriteHeader(&tar.Header{Name: "node/a", Typeflag: tar.TypeReg, Size: 1, Mode: 0o644})
		_, _ = w2.Write([]byte("x"))
		_ = w2.WriteHeader(&tar.Header{Name: "node/b", Typeflag: tar.TypeReg, Size: math.MaxInt64, Mode: 0o644})
	}
	var many []member
	for i := 0; i <= MaxArchiveEntries; i++ {
		many = append(many, member{name: fmt.Sprintf("node/%d", i), kind: tar.TypeDir})
	}
	twoMounts := concat(
		tarOf(t, member{name: "identity/", kind: tar.TypeDir}, member{name: "identity/key", kind: tar.TypeReg}, member{name: "identity/l", link: "key", kind: tar.TypeSymlink}),
		tarOf(t, member{name: "mysterium-node/", kind: tar.TypeDir}, member{name: "mysterium-node/keystore/", kind: tar.TypeDir}, member{name: "mysterium-node/keystore/a", kind: tar.TypeReg}, member{name: "mysterium-node/h", link: "./mysterium-node/keystore/a", kind: tar.TypeLink}),
	)
	dir := member{name: "data/", kind: tar.TypeDir}
	cases := []struct {
		name    string
		payload []byte
	}{
		{"sparse", gnuSparse(t, "node/big", big)},
		{"pax sparse", paxRaw(t, "node/big", map[string]string{"GNU.sparse.size": fmt.Sprint(big)}, 512)},
		{"file capability", paxFile(t, "node/run", capability, nil)},
		{"user xattr", paxFile(t, "node/f", map[string]string{"SCHILY.xattr.user.x": "y"}, nil)},
		{"acl", paxFile(t, "node/f", map[string]string{"SCHILY.acl.access": "user::rwx"}, nil)},
		{"pax global header", paxFile(t, "node/f", nil, map[string]string{"comment": "x"})},
		{"duplicate path", tarOf(t, member{name: "node/f", kind: tar.TypeReg}, member{name: "node/f", kind: tar.TypeReg})},
		{"duplicate after cleaning", tarOf(t, member{name: "node/f", kind: tar.TypeReg}, member{name: "./node//f", kind: tar.TypeReg})},
		{"hardlink to a later file", tarOf(t, member{name: "node/h", link: "node/f", kind: tar.TypeLink}, member{name: "node/f", kind: tar.TypeReg})},
		{"hardlink to a folder", tarOf(t, member{name: "node/d/", kind: tar.TypeDir}, member{name: "node/h", link: "node/d", kind: tar.TypeLink})},
		{"char device", tarOf(t, member{name: "node/dev", kind: tar.TypeChar})},
		{"fifo", tarOf(t, member{name: "node/p", kind: tar.TypeFifo})},
		{"absolute", tarOf(t, member{name: "/etc/passwd", kind: tar.TypeReg})},
		{"dot-dot", tarOf(t, member{name: "node/../../x", kind: tar.TypeReg})},
		{"newline in a name", tarOf(t, member{name: "node/a\nb", kind: tar.TypeReg})},
		{"control char in a target", tarOf(t, member{name: "node/s", link: "a\x01b", kind: tar.TypeSymlink})},
		{"time too far out", paxTime(t, "node/f", time.Unix(maxModTime, 0))},
		{"time too far back", paxTime(t, "node/f", time.Unix(-maxModTime, 0))},
		{"symlink out", tarOf(t, dir, member{name: "data/l", link: "../../etc", kind: tar.TypeSymlink})},
		{"absolute symlink", tarOf(t, dir, member{name: "data/l", link: "/etc", kind: tar.TypeSymlink})},
		{"through a link", tarOf(t, dir, member{name: "data/l", link: "sub", kind: tar.TypeSymlink}, member{name: "data/l/f", kind: tar.TypeReg})},
		{"hardlink other root", tarOf(t, dir, member{name: "data/h", link: "other/f", kind: tar.TypeLink})},
		{"size cap", sizeCap.Bytes()},
		{"size overflow", overflow.Bytes()},
		{"entry cap", tarOf(t, many...)},
		{"entry cap control", tarOf(t, many[:MaxArchiveEntries]...)},
		{"keeps only listed fields", keep.Bytes()},
		{"harmless pax", paxRaw(t, "node/f", map[string]string{"uid": "3000000", "gid": "3000001", "uname": "u", "mtime": "1767225600.5"}, 1)},
		{"dot hardlink", tarOf(t, member{name: "node/f", kind: tar.TypeReg}, member{name: "node/h", link: "./node/f", kind: tar.TypeLink})},
		{"two mounts", twoMounts},
		{"empty payload", nil},
	}
	var splits []vSplit
	for _, c := range cases {
		v := vSplit{Name: c.name}
		if len(c.payload) < 2<<20 {
			v.Payload = base64.StdEncoding.EncodeToString(c.payload)
		}
		out, err := SplitArchives(c.payload)
		if err != nil {
			v.Err = err.Error()
		} else if c.name != "entry cap control" { // 20000 entries: the Rust test counts them
			v.Out = map[string][]vEntry{}
			for k, a := range out {
				v.Out[k] = entriesOf(t, a)
			}
		}
		splits = append(splits, v)
	}

	// Judge: the confirmation, the live fingerprint and the clock.
	type vJudge struct {
		Found       bool   `json:"found"`
		StateID     string `json:"stateId"`
		ConfirmedAt *int64 `json:"confirmedAt"`
		Live        string `json:"live"`
		Now         int64  `json:"now"`
		Want        string `json:"want"`
	}
	now := time.Unix(1_800_000_000, 0)
	at := func(d time.Duration) *int64 { u := now.Add(-d).Unix(); return &u }
	var judges []vJudge
	for _, j := range []vJudge{
		{Found: false, Live: "abc"},
		{Found: true, StateID: "abc", ConfirmedAt: at(time.Hour), Live: "abc"},
		{Found: true, StateID: "abc", ConfirmedAt: at(time.Hour), Live: "def"},
		{Found: true, StateID: "", ConfirmedAt: at(time.Hour), Live: "def"},
		{Found: true, StateID: "", ConfirmedAt: at(time.Hour), Live: ""},
		{Found: true, StateID: "abc", ConfirmedAt: at(time.Hour), Live: ""},
		{Found: true, StateID: "abc", ConfirmedAt: at(MaxAge + time.Second), Live: "abc"},
		{Found: true, StateID: "abc", ConfirmedAt: at(MaxAge), Live: "abc"},
		{Found: true, StateID: "abc", ConfirmedAt: at(-time.Hour), Live: "abc"},
		{Found: true, StateID: "abc", ConfirmedAt: nil, Live: "abc"},
		{Found: true, StateID: "abc", ConfirmedAt: nil, Live: "xyz"},
	} {
		var found *Confirmation
		if j.Found {
			found = &Confirmation{StateID: j.StateID}
			if j.ConfirmedAt != nil {
				found.ConfirmedAt = time.Unix(*j.ConfirmedAt, 0)
			}
		}
		j.Now = now.Unix()
		j.Want = Judge(found, j.Live, now)
		judges = append(judges, j)
	}

	type vFact struct {
		Mounted bool   `json:"mounted"`
		Type    string `json:"type"`
		Name    string `json:"name"`
		Source  string `json:"source"`
		Created string `json:"created"`
	}
	type vPrint struct {
		Facts     map[string]vFact `json:"facts"`
		Container string           `json:"container"`
		Want      string           `json:"want"`
	}
	var prints []vPrint
	for _, p := range []vPrint{
		{Facts: map[string]vFact{}, Container: "c1"},
		{Facts: map[string]vFact{"/data": {Mounted: true, Type: "volume", Name: "v1", Created: "2026-01-01T00:00:00Z"}}, Container: "c1"},
		{Facts: map[string]vFact{"/data": {Mounted: true, Type: "volume", Name: "v1"}}, Container: "c1"},
		{Facts: map[string]vFact{"/b": {Mounted: true, Type: "bind", Source: "/srv/b"}, "/a": {Mounted: false}}, Container: "c9"},
	} {
		facts := map[string]MountFact{}
		for k, f := range p.Facts {
			facts[k] = MountFact{Mounted: f.Mounted, Type: f.Type, Name: f.Name, Source: f.Source, Created: f.Created}
		}
		p.Want = Fingerprint(facts, p.Container)
		prints = append(prints, p)
	}

	// Bundles Go seals: one with a passphrase, one to a recipient.
	passphrase := strings.Repeat("b19h-vector-", 2)
	seed := sha256.Sum256([]byte("b19h-recipient"))
	priv, err := ecdh.X25519().NewPrivateKey(seed[:])
	if err != nil {
		t.Fatal(err)
	}
	meta := map[string]any{"slug": "mysterium", "worker": "vector-box", "targets": []string{"/identity", "/var/lib/mysterium-node"}}
	pass, err := Seal(twoMounts, passphrase, "", meta)
	if err != nil {
		t.Fatal(err)
	}
	recip, err := Seal(twoMounts, "", hex.EncodeToString(priv.PublicKey().Bytes()), meta)
	if err != nil {
		t.Fatal(err)
	}
	keys := make([]string, 0)
	for k := range meta {
		keys = append(keys, k)
	}
	sort.Strings(keys)

	raw, err := json.MarshalIndent(map[string]any{
		"source":           "CashPilot-Desktop 9aeb83bc internal/statebackup",
		"split":            splits,
		"judge":            judges,
		"fingerprint":      prints,
		"passphraseBundle": base64.StdEncoding.EncodeToString(pass),
		"recipientBundle":  base64.StdEncoding.EncodeToString(recip),
		"payload":          base64.StdEncoding.EncodeToString(twoMounts),
	}, "", " ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(outPath, append(raw, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
