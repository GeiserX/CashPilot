// The pinned daemon.go supplies runDaemon, including its real signal context.
package main

import (
	"context"
	"errors"
	"log"
	"os"
)

type App struct {
	store string
}

func NewApp() *App { return &App{} }

func writeHelperRecord(dir string) {
	if dir != "." {
		panic("unexpected fixture directory")
	}
	log.Print("fixture: helper")
}

func (app *App) startCore(ctx context.Context) error {
	if ctx.Err() != nil {
		panic("unexpected early cancellation")
	}
	// Leave work for Shutdown even when creating the temporary store fails.
	if err := os.WriteFile("partial", nil, 0o600); err != nil {
		panic(err)
	}
	store, err := os.MkdirTemp("", "store-")
	if err != nil {
		return errors.New("synthetic startup failure")
	}
	app.store = store
	return nil
}

func (app *App) Shutdown(ctx context.Context) {
	if app.store != "" {
		if err := os.Remove(app.store); err != nil {
			panic(err)
		}
	}
	if err := os.Remove("partial"); err != nil {
		panic(err)
	}
	log.Printf("fixture: shutdown canceled=%t", ctx.Err() == context.Canceled)
}

func main() {
	log.SetFlags(0)
	log.SetOutput(os.Stdout)
	if err := runDaemon(); err != nil {
		log.Fatal(err)
	}
}
