// Compiled in the throwaway Go checkout only. Reuse 056620b's own JSON writer
// for a child the test started. Never download, launch or manage a real node.
package runtime

import (
	"os"
	"os/exec"
	"path/filepath"
)

func TrialNative(appDir string, pid int, stopped bool) error {
	p := NewNativeProcessProvider(appDir)
	child, err := os.FindProcess(pid)
	if err != nil {
		return err
	}
	defer child.Release()
	const slug = "mysterium"
	mp := &managedProcess{slug: slug, binPath: filepath.Join(appDir, "native", slug, "myst"), args: []string{"600"}, cmd: &exec.Cmd{Process: child}}
	if err := p.persistRunning(mp, registryDesc{URL: "fixture:local-sleeper"}); err != nil {
		return err
	}
	if stopped {
		return p.mutateRegistry(func(r *nativeRegistry) { markStopped(r, slug) })
	}
	return nil
}
