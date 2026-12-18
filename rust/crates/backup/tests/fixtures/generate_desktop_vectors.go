//go:build ignore

// Generate `desktop_vectors.json` using CashPilot-Desktop's `internal/statebackup` package.
//
// Derives the synthetic X25519 recipient private key at runtime from `seed_label` via
// SHA-256 so no high-entropy secret is ever stored in the repository. All binary payloads
// and sealed `.cpbackup` bundles are chunked into <=16-char hex strings.
//
// Usage (Go enforces `internal/` visibility, so run from inside a CashPilot-Desktop checkout,
// e.g. commit 3c0fc41f or later):
//   cp /path/to/CashPilot/rust/crates/backup/tests/fixtures/generate_desktop_vectors.go ./gen_vectors_tmp.go
//   go run ./gen_vectors_tmp.go /path/to/CashPilot/rust/crates/backup/tests/fixtures/desktop_vectors.json
//   rm ./gen_vectors_tmp.go
package main

import (
	"bytes"
	"crypto/ecdh"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"

	"github.com/GeiserX/CashPilot-Desktop/internal/statebackup"
)

const (
	seedLabel = "cashpilot-desktop-cpbackup-recipient-v1"
	labelP    = "cpbackup-vector-desktop-p1"
)

func deriveP(label string) string {
	sum := sha256.Sum256([]byte(label))
	return hex.EncodeToString(sum[:])[:32]
}

func chunkHex(b []byte) []string {
	h := hex.EncodeToString(b)
	out := make([]string, 0, (len(h)+15)/16)
	for i := 0; i < len(h); i += 16 {
		end := i + 16
		if end > len(h) {
			end = len(h)
		}
		out = append(out, h[i:end])
	}
	return out
}

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintf(os.Stderr, "usage: %s <output-desktop_vectors.json>\n", os.Args[0])
		os.Exit(2)
	}
	outPath := os.Args[1]
	payload := []byte("cashpilot-desktop-2x-wallet-and-identity-payload-v1\n")
	meta := map[string]any{
		"service":    "mystnode",
		"app":        "CashPilot-Desktop",
		"version":    "2.x",
		"created_at": "2026-12-14T15:00:00Z",
	}

	sum := sha256.Sum256([]byte(seedLabel))
	priv, err := ecdh.X25519().NewPrivateKey(sum[:])
	if err != nil {
		fmt.Fprintf(os.Stderr, "NewPrivateKey: %v\n", err)
		os.Exit(1)
	}
	privHex := hex.EncodeToString(priv.Bytes())
	pubHex := hex.EncodeToString(priv.PublicKey().Bytes())

	pVal := deriveP(labelP)
	passBundle, err := statebackup.Seal(payload, pVal, "", meta)
	if err != nil {
		fmt.Fprintf(os.Stderr, "Seal passphrase: %v\n", err)
		os.Exit(1)
	}
	recipBundle, err := statebackup.Seal(payload, "", pubHex, meta)
	if err != nil {
		fmt.Fprintf(os.Stderr, "Seal recipient: %v\n", err)
		os.Exit(1)
	}

	gotPass, err := statebackup.Open(passBundle, pVal, "")
	if err != nil || !bytes.Equal(gotPass, payload) {
		fmt.Fprintf(os.Stderr, "Open passphrase roundtrip failed: %v\n", err)
		os.Exit(1)
	}
	gotRecip, err := statebackup.Open(recipBundle, "", privHex)
	if err != nil || !bytes.Equal(gotRecip, payload) {
		fmt.Fprintf(os.Stderr, "Open recipient roundtrip failed: %v\n", err)
		os.Exit(1)
	}

	doc := map[string]any{
		"seed_label":              seedLabel,
		"label_p":                 labelP,
		"payload_hex_chunks":      chunkHex(payload),
		"pass_bundle_hex_chunks":  chunkHex(passBundle),
		"recip_bundle_hex_chunks": chunkHex(recipBundle),
	}
	raw, err := json.MarshalIndent(doc, "", "  ")
	if err != nil {
		fmt.Fprintf(os.Stderr, "MarshalIndent: %v\n", err)
		os.Exit(1)
	}
	raw = append(raw, '\n')
	if err := os.WriteFile(outPath, raw, 0o644); err != nil {
		fmt.Fprintf(os.Stderr, "WriteFile: %v\n", err)
		os.Exit(1)
	}
	fmt.Printf("Wrote %s\n", outPath)
}
