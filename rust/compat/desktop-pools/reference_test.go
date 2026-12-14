package incomeexport

import (
	"context"
	"encoding/json"
	"flag"
	"os"
	"testing"

	"github.com/GeiserX/CashPilot-Desktop/internal/store"
)

// Mirror the pinned app.go branch. Supply labels directly with a nil
// selection error instead of opening the app or consulting its configuration.
func selection(rows []store.DailyBalance, slug, hash string, err error) *store.DailyBalance {
	activePool := map[string]store.DailyBalance{}
	for _, row := range rows {
		if err == nil && hash != "" && row.PoolAddressHash == hash {
			activePool[slug] = row
		}
	}
	if match, ok := activePool[slug]; ok {
		return &match
	}
	return nil
}

func TestDesktopPoolsReplay(t *testing.T) {
	args := flag.Args()
	seed := len(args) == 1 && args[0] == "seed"
	s, err := store.OpenPoolFixture(seed)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := s.Close(); err != nil {
			t.Fatal(err)
		}
	}()
	if seed {
		return
	}
	start, end, hashes := args[0], args[1], args[2:]
	pools := map[string]any{}
	for _, slug := range []string{"supportxmr", "ocean"} {
		// The Go method has a lower bound only. Retain its original order
		// and apply the same inclusive upper bound as the Rust loader.
		rows := []store.DailyBalance{}
		for _, row := range s.ListPoolBalances(slug, 30) {
			if row.Day <= end {
				rows = append(rows, row)
			}
		}
		selected := map[string]*store.DailyBalance{}
		for _, hash := range hashes {
			selected[hash] = selection(rows, slug, hash, nil)
		}
		pools[slug] = map[string]any{"rows": rows, "active": selected}
	}
	closes, err := s.ListIncomeDailyReadings(end)
	if err != nil {
		t.Fatal(err)
	}
	result, err := BuildCSV(context.Background(), Input{
		Start: start, End: end, Currency: "USD", Readings: closes,
		IsPool: func(slug string) bool { return slug == "supportxmr" || slug == "ocean" },
		RatesFrom: func(_ context.Context, firstDay string) (map[string]float64, error) {
			return map[string]float64{firstDay: 1}, nil
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := json.NewEncoder(os.Stdout).Encode(map[string]any{
		"pools": pools, "csv": string(result.Data),
	}); err != nil {
		t.Fatal(err)
	}
}
