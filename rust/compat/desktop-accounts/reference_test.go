package store

import (
	"database/sql"
	"encoding/json"
	"flag"
	"os"
	"strconv"
	"testing"
)

// The driver runs one operation per process. Construct the store at its SQL
// boundary so Open never asks the OS for a master key.
func TestDesktopAccountReplay(t *testing.T) {
	check := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	args := flag.Args()
	name := "fixture.db"
	if args[0] == "store-seed" || args[0] == "store-pending" {
		name = "cashpilot-desktop.db"
	}
	db, err := sql.Open("sqlite", name+busyTimeoutDSN)
	check(err)
	db.SetMaxOpenConns(1)
	s := &Store{db: db}
	defer func() { check(s.Close()) }()

	switch args[0] {
	case "store-seed":
		// Keep the fresh #553 layout, including the original account_id position.
		check(s.migrate())
		_, err := s.SaveEarnings(EarningsRecord{
			Platform: "honeygain", Balance: 99, Currency: "USD", CreatedAt: "2025-03-01T00:00:00Z",
		})
		check(err)
		check(s.ConfirmAccountBalances("server", "other", 1))
		_, err = s.SaveEarnings(EarningsRecord{
			Platform: "grass", AccountID: "go", Balance: 5, Currency: "USD", CreatedAt: "2025-03-01T10:00:00Z",
		})
		check(err)
		check(s.ConfirmAccountBalances("server", "desktop", 2))
	case "legacy":
		// Match TestAccountMigrationLeavesLegacyReadingsUnassigned at #553.
		check(s.migrate())
		_, err := db.Exec(`
			ALTER TABLE earnings DROP COLUMN account_id;
			DROP TABLE earnings_accounts;
			DROP TABLE earnings_imports;
			INSERT INTO earnings(platform,balance,currency,created_at)
			VALUES('honeygain',99,'USD','2025-03-01T00:00:00Z');
		`)
		check(err)
	case "upgrade":
		check(s.migrate())
	case "confirm":
		through, err := strconv.ParseInt(args[3], 10, 64)
		check(err)
		check(s.ConfirmAccountBalances(args[1], args[2], through))
	case "pending", "store-pending":
		days, err := strconv.Atoi(args[3])
		check(err)
		rows, through, err := s.PendingAccountBalances(args[1], args[2], days)
		check(err)
		if rows == nil {
			rows = []DailyBalance{}
		}
		check(json.NewEncoder(os.Stdout).Encode(map[string]any{"rows": rows, "through": through}))
	default:
		t.Fatal("unknown operation")
	}
}
