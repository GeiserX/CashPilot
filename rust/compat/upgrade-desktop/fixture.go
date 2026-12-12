// Host-side fixture for the pinned release. Run through run.py only.
package main

import (
	"fmt"
	"log"
	"maps"
	"os"
	"slices"

	"github.com/GeiserX/CashPilot-Desktop/internal/store"
)

const (
	slug   = "compat-fixture"
	detail = `{"nodes":[{"name":"synthetic","amount":0.125}]}`
)

var credentials = map[string]string{"label": "fixture-only", "note": "π / café"}
var latest = store.EarningsRecord{
	Platform: slug, Balance: 12.375, Currency: "USD",
	PoolAddressHash: "synthetic-pool", CreatedAt: "2026-01-02T00:00:00.5Z",
}

func seed(s *store.Store) error {
	if err := s.SaveCredentials(slug, credentials); err != nil {
		return err
	}
	if err := s.SaveServiceDetail(slug, detail); err != nil {
		return err
	}
	if err := s.UpsertDeployment(store.Deployment{
		Slug: slug, ContainerID: "fixture-container", Name: "synthetic",
		Image: "fixture:v1", Status: "running", Runtime: "docker",
		CPUPercent: 2.5, MemoryMB: 32.25,
	}); err != nil {
		return err
	}
	if err := s.SetCustomImage(slug, "fixture:pinned"); err != nil {
		return err
	}
	if err := s.SetInstances(slug, 3); err != nil {
		return err
	}
	if err := s.SetWalletAddress(slug, "synthetic-address"); err != nil {
		return err
	}
	if _, err := s.SaveEarnings(store.EarningsRecord{
		Platform: slug, Error: "fixture failure", ErrorKind: "unread",
		Currency: "USD", CreatedAt: "2026-01-02T00:00:00Z",
	}); err != nil {
		return err
	}
	if _, err := s.SaveEarnings(latest); err != nil {
		return err
	}
	s.RecordEvent("gone", "removed", "fixture")
	s.RecordEvent(slug, "removed", "still deployed")
	s.RecordEvent("back", "removed", "fixture")
	s.RecordEvent("back", "restored", "fixture")
	if _, err := s.UpsertFleetHeartbeat(store.FleetDevice{
		Kind: "worker", Name: "fixture-node", Services: []string{slug}, EgressIP: "192.0.2.1",
	}); err != nil {
		return err
	}
	if err := s.SetFleetDeviceKey("worker", "fixture-node", store.HashFleetKey("synthetic")); err != nil {
		return err
	}
	return s.ConfirmFleetDeviceKey("worker", "fixture-node")
}

func verify(s *store.Store) error {
	values, err := s.GetCredentials(slug)
	if err != nil {
		return err
	}
	if !maps.Equal(values, credentials) {
		return fmt.Errorf("credential round trip failed")
	}
	got, err := s.GetServiceDetail(slug)
	if err != nil {
		return err
	}
	if got != detail {
		return fmt.Errorf("service detail mismatch")
	}
	d, found, err := s.GetDeployment(slug)
	if err != nil {
		return err
	}
	if !found || d.CustomImage != "fixture:pinned" || d.Instances != 3 || d.WalletAddress != "synthetic-address" {
		return fmt.Errorf("deployment mismatch")
	}
	if !slices.Equal(s.ListLatestEarnings(), []store.EarningsRecord{latest}) {
		return fmt.Errorf("latest earnings mismatch")
	}
	hash, confirmed, err := s.FleetDeviceKeyState("worker", "fixture-node")
	if err != nil {
		return err
	}
	if !confirmed || hash != store.HashFleetKey("synthetic") {
		return fmt.Errorf("fleet state mismatch")
	}
	return nil
}

func run(mode string) (err error) {
	if mode == "seed" {
		if err := os.Mkdir("data", 0o700); err != nil {
			return err
		}
	} else if _, err := os.Stat("data/cashpilot-desktop.db"); err != nil {
		return err
	}
	s, err := store.Open("data")
	if err != nil {
		return err
	}
	defer func() {
		if closeErr := s.Close(); closeErr != nil && err == nil {
			err = closeErr
		}
	}()
	if mode == "seed" {
		if err := seed(s); err != nil {
			return err
		}
	}
	return verify(s)
}

func main() {
	if len(os.Args) != 2 || (os.Args[1] != "seed" && os.Args[1] != "verify") {
		log.Fatal("expected seed or verify")
	}
	if err := run(os.Args[1]); err != nil {
		log.Fatal(err)
	}
}
