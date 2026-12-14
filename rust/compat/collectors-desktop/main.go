// Command main replays synthetic balance responses through the Desktop registry.
package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"strings"

	"github.com/GeiserX/CashPilot-Desktop/internal/collectors"
)

type vector struct {
	Name       string
	Slug       string
	Method     string
	PathSuffix string `json:"path_suffix"`
	Status     int
	Body       string
}

type result struct {
	Name     string   `json:"name"`
	State    string   `json:"state"`
	Balance  *float64 `json:"balance"`
	Currency *string  `json:"currency"`
}

type step struct {
	method, suffix string
	status         int
	body           string
}

type transport struct {
	name    string
	pending []step
}

// A protocol mismatch must never pass as an expected collector error.
func (t *transport) RoundTrip(req *http.Request) (*http.Response, error) {
	if req.Body != nil {
		defer req.Body.Close()
	}
	if len(t.pending) == 0 {
		panic(fmt.Sprintf("%s: extra %s %s", t.name, req.Method, req.URL.Path))
	}
	want := t.pending[0]
	t.pending = t.pending[1:]
	if req.Method != want.method || !strings.HasSuffix(req.URL.Path, want.suffix) {
		panic(fmt.Sprintf("%s: want %s ...%s, got %s %s", t.name, want.method, want.suffix, req.Method, req.URL.Path))
	}
	return &http.Response{
		Request: req, StatusCode: want.status, Header: make(http.Header),
		Body: io.NopCloser(strings.NewReader(want.body)),
	}, nil
}

var logins = map[string]step{
	"earnfm":    {"POST", "/auth/v1/token", 200, `{"access_token":"fixture"}`},
	"honeygain": {"POST", "/users/tokens", 200, `{"data":{"access_token":"fixture"}}`},
	"iproyal":   {"POST", "/users/tokens", 200, `{"access_token":"fixture"}`},
	"repocket":  {"POST", "/accounts:signInWithPassword", 200, `{"idToken":"fixture"}`},
}

func replay(v vector) result {
	t := &transport{name: v.Name}
	inputs := make(map[string]string)
	switch v.Slug {
	case "vast-ai":
		inputs["VAST_API_KEY"] = "fixture"
	case "traffmonetizer":
		inputs["TRAFFMONETIZER_TOKEN"] = "fixture"
	default:
		login, ok := logins[v.Slug]
		if !ok {
			panic(v.Name + ": no replay setup")
		}
		t.pending = append(t.pending, login)
		prefix := strings.ToUpper(v.Slug)
		if v.Slug == "iproyal" {
			prefix = "IPROYALPAWNS"
		}
		inputs[prefix+"_EMAIL"] = "fixture@example.test"
		inputs[prefix+"_PASSWORD"] = "fixture"
	}

	// The Go transport retries an outage twice. Rust consumes the final response.
	attempts := 1
	if v.Status == 503 {
		attempts = 3
	}
	for range attempts {
		t.pending = append(t.pending, step{v.Method, v.PathSuffix, v.Status, v.Body})
	}
	got, err := collectors.ReplayBalance(v.Slug, &http.Client{Transport: t}, inputs)
	if len(t.pending) != 0 {
		panic(fmt.Sprintf("%s: %d unused responses", v.Name, len(t.pending)))
	}
	if err != nil {
		// Only decoding errors are expected after a successful HTTP response.
		var syntax *json.SyntaxError
		var wrongType *json.UnmarshalTypeError
		if v.Status == 200 && !errors.As(err, &syntax) && !errors.As(err, &wrongType) {
			panic(v.Name + ": unexpected error after HTTP 200")
		}
		if got != (collectors.Result{}) {
			panic(v.Name + ": error returned with a populated result")
		}
		return result{Name: v.Name, State: "error"}
	}
	if got.Platform != v.Slug || got.Error != "" {
		panic(v.Name + ": unexpected platform or embedded error")
	}
	return result{v.Name, "reading", &got.Balance, &got.Currency}
}

func main() {
	// Also fail closed if a collector bypasses the injected client.
	http.DefaultTransport = &transport{name: "unexpected default HTTP client"}
	var vectors []vector
	decoder := json.NewDecoder(os.Stdin)
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&vectors); err != nil {
		panic(err)
	}
	results := make([]result, 0, len(vectors))
	for _, v := range vectors {
		results = append(results, replay(v))
	}
	if err := json.NewEncoder(os.Stdout).Encode(results); err != nil {
		panic(err)
	}
}
