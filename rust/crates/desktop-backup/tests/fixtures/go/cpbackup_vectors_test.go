// Go fixed vectors for the `cpbackup` command (B14), from CashPilot-Desktop 9aeb83bc
// cmd/cpbackup. Run with tests/fixtures/generate_go_vectors.sh: it adds this file to
// that package through `go test -overlay`, so the Go tree is never edited. It opens
// the bundles statebackup_vectors_test.go sealed, with the same run-time secrets.
package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

type vRun struct {
	Name   string   `json:"name"`
	Args   []string `json:"args"`
	Secret string   `json:"secret"`
	Code   int      `json:"code"`
	Stdout string   `json:"stdout"`
	Stderr string   `json:"stderr"`
}

func TestB19hCpbackupVectors(t *testing.T) {
	in, outPath := os.Getenv("B19H_VECTORS_IN"), os.Getenv("B19H_CPBACKUP_OUT")
	if in == "" || outPath == "" {
		t.Skip("B19H_VECTORS_IN or B19H_CPBACKUP_OUT not set")
	}
	raw, err := os.ReadFile(in)
	if err != nil {
		t.Fatal(err)
	}
	var v struct {
		PassphraseBundle string `json:"passphraseBundle"`
		RecipientBundle  string `json:"recipientBundle"`
	}
	if err := json.Unmarshal(raw, &v); err != nil {
		t.Fatal(err)
	}
	passphrase := strings.Repeat("b19h-vector-", 2)
	seed := sha256.Sum256([]byte("b19h-recipient"))
	key := hex.EncodeToString(seed[:])

	// Placeholders the Rust test swaps for its own folder: BUNDLES and OUT.
	bundles := t.TempDir()
	write := func(name string, data []byte) {
		if err := os.WriteFile(filepath.Join(bundles, name), data, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	dec := func(s string) []byte {
		b, err := base64.StdEncoding.DecodeString(s)
		if err != nil {
			t.Fatal(err)
		}
		return b
	}
	write("pass.cpbackup", dec(v.PassphraseBundle))
	write("recip.cpbackup", dec(v.RecipientBundle))
	write("junk.cpbackup", []byte("not a backup"))
	v9 := []byte(`{"magic":"CASHPILOT-BACKUP","version":9}`)
	write("v9.cpbackup", append([]byte{0, 0, 0, byte(len(v9))}, v9...))

	cases := []vRun{
		{Name: "no args", Args: nil},
		{Name: "unknown command", Args: []string{"open"}},
		{Name: "no out", Args: []string{"decrypt", "BUNDLES/pass.cpbackup"}},
		{Name: "no file", Args: []string{"decrypt", "--out", "OUT/a"}},
		{Name: "unknown flag", Args: []string{"decrypt", "BUNDLES/pass.cpbackup", "--nope"}},
		{Name: "out missing its value", Args: []string{"decrypt", "BUNDLES/pass.cpbackup", "--out"}},
		{Name: "missing file", Args: []string{"decrypt", "BUNDLES/none.cpbackup", "--out", "OUT/a"}},
		{Name: "unsupported version", Args: []string{"decrypt", "BUNDLES/v9.cpbackup", "--out", "OUT/a"}},
		{Name: "not a bundle", Args: []string{"decrypt", "BUNDLES/junk.cpbackup", "--out", "OUT/a"}},
		{Name: "passphrase", Args: []string{"decrypt", "BUNDLES/pass.cpbackup", "--out", "OUT/p"}, Secret: passphrase},
		{Name: "again into the same folder", Args: []string{"decrypt", "BUNDLES/pass.cpbackup", "--out", "OUT/p"}, Secret: passphrase},
		{Name: "out first", Args: []string{"decrypt", "--out=OUT/q", "BUNDLES/pass.cpbackup"}, Secret: passphrase},
		{Name: "wrong passphrase", Args: []string{"decrypt", "BUNDLES/pass.cpbackup", "--out", "OUT/w"}, Secret: passphrase + "x"},
		{Name: "empty passphrase", Args: []string{"decrypt", "BUNDLES/pass.cpbackup", "--out", "OUT/e"}, Secret: ""},
		{Name: "recipient", Args: []string{"decrypt", "BUNDLES/recip.cpbackup", "-out", "OUT/r"}, Secret: "  " + key + "\t"},
		{Name: "empty key", Args: []string{"decrypt", "BUNDLES/recip.cpbackup", "--out", "OUT/k"}, Secret: " "},
		{Name: "key not hex", Args: []string{"decrypt", "BUNDLES/recip.cpbackup", "--out", "OUT/k"}, Secret: "zz"},
		{Name: "key too short", Args: []string{"decrypt", "BUNDLES/recip.cpbackup", "--out", "OUT/k"}, Secret: key[:62]},
		{Name: "wrong key", Args: []string{"decrypt", "BUNDLES/recip.cpbackup", "--out", "OUT/k"}, Secret: strings.Repeat("11", 32)},
	}
	outs := t.TempDir()
	swap := strings.NewReplacer("BUNDLES", bundles, "OUT", outs)
	back := strings.NewReplacer(bundles, "BUNDLES", outs, "OUT")
	for i, c := range cases {
		args := make([]string, len(c.Args))
		for j, a := range c.Args {
			args[j] = swap.Replace(a)
		}
		var stdout, stderr bytes.Buffer
		secret := c.Secret
		cases[i].Code = run(args, &stdout, &stderr, func(string) (string, error) { return secret, nil }, createArchive)
		cases[i].Stdout = back.Replace(stdout.String())
		cases[i].Stderr = back.Replace(stderr.String())
	}
	// Keep no working secret in the fixture: the Rust test derives them again.
	for i := range cases {
		if len(cases[i].Secret) > 8 {
			cases[i].Secret = "DERIVED"
		}
	}
	var files []string
	_ = filepath.Walk(outs, func(path string, info os.FileInfo, err error) error {
		if err == nil && !info.IsDir() {
			rel, _ := filepath.Rel(outs, path)
			files = append(files, filepath.ToSlash(rel))
		}
		return nil
	})
	data, err := json.MarshalIndent(map[string]any{
		"source": "CashPilot-Desktop 9aeb83bc cmd/cpbackup",
		"runs":   cases,
		"files":  files,
	}, "", " ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(outPath, append(data, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
