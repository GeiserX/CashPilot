// Built inside the public 2.x tree. Only the hosted trial accounts may register a systemd user unit.
package main

import (
	"bufio"
	"encoding/base64"
	"fmt"
	"os"
	"os/signal"
	"path/filepath"
	goruntime "runtime"
	"strconv"
	"syscall"
	"time"

	"github.com/GeiserX/CashPilot-Desktop/internal/bgservice"
	"github.com/GeiserX/CashPilot-Desktop/internal/config"
	"github.com/GeiserX/CashPilot-Desktop/internal/runtime"
	"github.com/GeiserX/CashPilot-Desktop/internal/stall"
	"github.com/GeiserX/CashPilot-Desktop/internal/store"
	"github.com/zalando/go-keyring"
)

type memory map[string]string

func (r memory) Get(_, user string) (string, error) {
	if v, ok := r[user]; ok {
		return v, nil
	}
	return "", keyring.ErrNotFound
}
func (r memory) Set(_, user, value string) error { r[user] = value; return nil }
func (r memory) Delete(_, user string) error     { delete(r, user); return nil }
func must(e error) {
	if e != nil {
		panic(e)
	}
}
func require(ok bool) {
	if !ok {
		panic("2.x fixture mismatch")
	}
}

func main() {
	root := os.Getenv("CASHPILOT_DESKTOP_DATA_DIR")
	home := os.Getenv("HOME")
	ordinary := root == "" && (home == "/home/cptrial9" || home == "/home/cptrial10" || home == "/home/cptrial11")
	if ordinary {
		require(goruntime.GOOS == "linux")
		_, e := os.Stat(filepath.Join(home, ".hosted-trial"))
		must(e)
		require(os.Getenv("XDG_DATA_HOME") == "")
		root = filepath.Join(home, ".local", "share", "cashpilot-desktop")
		if os.Args[1] == "install" {
			exe, e := os.Executable()
			must(e)
			must(bgservice.New("", "").Install(exe, []string{"--daemon"}))
			return
		}
	} else {
		require(filepath.IsAbs(home) && filepath.Dir(root) == home && os.Getenv("CASHPILOT_UPGRADE_FIXTURE") == "disposable")
	}
	require(os.Getenv("DOCKER_HOST") == "" && os.Getenv("DOCKER_CONTEXT") == "")
	// Same deterministic bytes as the Rust suite's in-memory keychain.
	bytes := make([]byte, 32)
	for i := range bytes {
		bytes[i] = byte(i)
	}
	config.SetCredentialKeyringForTest(memory{"credential-master-key": base64.StdEncoding.EncodeToString(bytes)})
	m, e := config.NewManager()
	must(e)
	require(m.AppDir() == root)
	s, e := store.Open(m.DataDir())
	must(e)
	mode := os.Args[1]
	if mode == "native-running" || mode == "native-stopped" {
		c := m.Config()
		c.FirstRunComplete = true
		c.Mode = "lead"
		c.UpdateCheckOff = true
		must(m.Save(c))
		pid, e := strconv.Atoi(os.Args[2])
		must(e)
		require(pid > 1)
		stopped := mode == "native-stopped"
		must(runtime.TrialNative(root, pid, stopped))
		state, id := "running", os.Args[2]
		if stopped {
			state, id = "stopped", "0"
		}
		must(s.RecordDeployment(store.Deployment{Slug: "mysterium", Name: "cashpilot-mysterium", ContainerID: id, Status: state, Runtime: runtime.NativeRuntimeKind, Image: "fixture:local-sleeper"}))
		must(s.Close())
		return
	}
	if ordinary && mode == "--daemon" {
		require(len(os.Args) == 2 && os.Getenv("INVOCATION_ID") != "")
		stop := make(chan os.Signal, 1)
		signal.Notify(stop, syscall.SIGTERM, os.Interrupt)
		must(os.WriteFile(filepath.Join(home, ".helper-ready"), []byte(strconv.Itoa(os.Getpid())), 0600))
		<-stop
		must(s.Close())
		return
	}
	if mode == "--daemon" || mode == "--window" {
		fmt.Println("ready")
		_, _ = bufio.NewReader(os.Stdin).ReadString('\n')
		must(s.Close())
		return
	}
	if mode == "seed" {
		c := m.Config()
		c.FirstRunComplete = true
		c.Mode = "lead"
		c.Isolation = "on"
		c.ActivityEnabled = true
		c.DisplayCurrency = "EUR"
		c.Timezone = "Europe/Madrid"
		c.Language = "en"
		c.RuntimeProvider = "docker"
		c.UpdateCheckOff = true
		c.CollectIntervalMinutes = 47
		c.RetentionDays = 120
		must(m.Save(c))
		for i, slug := range []string{"trial", "guard", "pending"} {
			status := "exited"
			if i == 0 {
				status = "running"
			}
			must(s.RecordDeployment(store.Deployment{Slug: slug, Name: "cashpilot-" + slug, ContainerID: os.Args[2+i], Status: status, Runtime: "docker", Image: "alpine:3.21.3"}))
			must(s.SaveCredentials(slug, map[string]string{"LOGIN": "trial form text " + slug}))
		}
		must(s.SetInstances("trial", 2))
		now := time.Now().UTC()
		for i, amount := range []float64{2.25, 5.50, 3.25, 6.75} {
			slug := []string{"trial", "guard"}[i%2]
			_, e = s.SaveEarnings(store.EarningsRecord{Platform: slug, Balance: amount, Currency: "USD", CreatedAt: now.Add(time.Duration(i-4) * 24 * time.Hour).Format(time.RFC3339Nano)})
			must(e)
		}
		// Usage and stall detection run automatically in this version. Use the actual
		// twelve-hour rule and judge, with one idle copy and one carrying traffic.
		must(s.RecordUsage(func(b map[string]store.UsageBaseline) ([]store.UsageHour, map[string]store.UsageBaseline) {
			var rows []store.UsageHour
			for i := 0; i < 13; i++ {
				for n, name := range []string{"cashpilot-trial", "cashpilot-trial-2"} {
					tx := int64(20000000*n + 1)
					rows = append(rows, store.UsageHour{Slug: "trial", Container: name, Hour: stall.LastWholeHour(now.Unix()) - int64(i)*3600, Beats: 1, TxBytes: &tx, NetSeconds: 3600})
				}
			}
			return rows, b
		}))
		usage, e := s.UsageHours(0)
		must(e)
		stalled, _ := stall.Judge(usage, stall.Spec{Share: 0.05, PeerMinBytes: 10000000, Hours: 12}, now.Unix())
		require(len(stalled) == 1)
		n, e := s.RecordActivity(now.Unix(), []store.ActivitySample{{Container: "cashpilot-trial", WindowEnd: now.Unix(), Status: "ok", NetworkMode: "bridge"}}, now, nil)
		must(e)
		require(n == 1)
		// 2.x internal/runtime/fence_gated_start.go records one exact name per line.
		must(os.WriteFile(filepath.Join(m.DataDir(), "fence_gated_stopped"), []byte("cashpilot-guard\n"), 0600))
		fmt.Println("2.x wrote config, encrypted logins, deployments, four readings, 26 usage rows, activity and one judged stall")
	}
	require(mode == "seed" || mode == "check")
	c := m.Config()
	require(c.Mode == "lead" && c.DisplayCurrency == "EUR" && c.ActivityEnabled && c.Timezone == "Europe/Madrid" && c.CollectIntervalMinutes == 47)
	deps, e := s.Deployments()
	must(e)
	require(len(deps) == 3)
	for i, slug := range []string{"trial", "guard", "pending"} {
		d, ok, e := s.GetDeployment(slug)
		must(e)
		require(ok && d.ContainerID == os.Args[2+i])
		login, e := s.GetCredentials(slug)
		must(e)
		require(login["LOGIN"] == "trial form text "+slug)
	}
	latest := s.ListLatestEarnings()
	var total float64
	for _, r := range latest {
		total += r.Balance
	}
	require(len(latest) == 2 && total == 10)
	daily, e := s.DailyBalances(30)
	must(e)
	require(len(daily) == 4)
	must(s.Close())
	fmt.Println("2.x read back three services and logins, four history rows, latest total USD 10.00")
}
