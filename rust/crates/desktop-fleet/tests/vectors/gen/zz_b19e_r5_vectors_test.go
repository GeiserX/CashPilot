// Generator for the B19e round 5 Go parity vectors (the services column).
//
// This file is NOT built by cargo. It runs inside a CashPilot-Desktop checkout
// (25918aa) as internal/zzvectors/zz_b19e_r5_vectors_test.go:
//
//	CP_OUT=<dir> go test ./internal/zzvectors/ -run TestB19eR5Vectors -count=1
//
// Every value comes from Go's own store (internal/store):
//   - heartbeatServices (fleet_server.go:536-554) returns a nil slice for a worker that
//     runs nothing, and UpsertFleetHeartbeat (store.go:1109) stores json.Marshal(nil).
//     The raw column bytes it leaves are recorded as idle_heartbeat_services;
//   - for each starting value of fleet_devices.services, what MarkFleetCopy,
//     DropFleetService and the strict FleetDevices read (what copiesLeft uses) do.
package zzvectors

import (
	"database/sql"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"github.com/GeiserX/CashPilot-Desktop/internal/store"
)

type r5Case struct {
	Raw string `json:"raw"`
	// MarkFleetCopy(id, "svc", 1, "running"): the services column after, or the error.
	MarkServices string `json:"mark_services"`
	MarkErr      bool   `json:"mark_err"`
	// DropFleetService(id, "svc"): the services column after, or the error.
	DropServices string `json:"drop_services"`
	DropErr      bool   `json:"drop_err"`
	// FleetDevices() (strict): the device's services, or the error.
	ReadServices []string `json:"read_services"`
	ReadErr      bool     `json:"read_err"`
}

func r5Open(t *testing.T) (*store.Store, *sql.DB, int64) {
	dir := t.TempDir()
	s, err := store.Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = s.Close() })
	// A worker heartbeat with no containers and no apps: heartbeatServices gives nil.
	var idle []string
	d, err := s.UpsertFleetHeartbeat(store.FleetDevice{Name: "idle-worker", Kind: "worker", Services: idle})
	if err != nil {
		t.Fatal(err)
	}
	db, err := sql.Open("sqlite", filepath.Join(dir, "cashpilot-desktop.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })
	return s, db, d.ID
}

func r5Column(t *testing.T, db *sql.DB, id int64) string {
	var raw string
	if err := db.QueryRow(`SELECT services FROM fleet_devices WHERE id = ?`, id).Scan(&raw); err != nil {
		t.Fatal(err)
	}
	return raw
}

func TestB19eR5Vectors(t *testing.T) {
	out := os.Getenv("CP_OUT")
	if out == "" {
		t.Skip("CP_OUT not set")
	}
	_, db, id := r5Open(t)
	idle := r5Column(t, db, id)
	if idle != "null" {
		t.Fatalf("idle heartbeat stored %q, want null", idle)
	}

	var cases []r5Case
	for _, raw := range []string{idle, "", "[]", `["svc"]`, `["other","svc"]`, " null ", "not json"} {
		c := r5Case{Raw: raw}
		set := func(db *sql.DB, id int64) {
			if _, err := db.Exec(`UPDATE fleet_devices SET services = ? WHERE id = ?`, raw, id); err != nil {
				t.Fatal(err)
			}
		}
		{
			s, db, id := r5Open(t)
			set(db, id)
			if err := s.MarkFleetCopy(id, "svc", 1, "running"); err != nil {
				c.MarkErr = true
			}
			c.MarkServices = r5Column(t, db, id)
		}
		{
			s, db, id := r5Open(t)
			set(db, id)
			if err := s.DropFleetService(id, "svc"); err != nil {
				c.DropErr = true
			}
			c.DropServices = r5Column(t, db, id)
		}
		{
			s, db, id := r5Open(t)
			set(db, id)
			devices, err := s.FleetDevices()
			if err != nil {
				c.ReadErr = true
			} else {
				c.ReadServices = []string{}
				for _, d := range devices {
					if d.ID == id {
						c.ReadServices = append(c.ReadServices, d.Services...)
					}
				}
			}
		}
		cases = append(cases, c)
	}
	body, err := json.MarshalIndent(map[string]any{
		"source":                  "CashPilot-Desktop 25918aa internal/store via zz_b19e_r5_vectors_test.go",
		"idle_heartbeat_services": idle,
		"cases":                   cases,
	}, "", "  ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(out, "go_r5_services.json"), append(body, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
