// This file exists only in the build overlay for the pinned collectors package.
package collectors

import (
	"context"
	"net/http"
)

// ReplayBalance returns the raw collector result before record conversion or storage.
func ReplayBalance(slug string, client *http.Client, inputs map[string]string) (Result, error) {
	retryBaseWait = 0
	registry := NewRegistry(nil, WithHTTPClient(client))
	return collectorDispatch[slug](registry, context.Background(), inputs)
}
