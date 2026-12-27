//go:build unix

package cli

import (
	"os"
	"os/exec"
	"syscall"
)

// StartDetachedSender starts exe with args in a new session, with stdin, stdout
// and stderr on the null device, and returns without waiting: the command that
// called it never waits on the network, and the sender outlives it.
func StartDetachedSender(exe string, args []string) error {
	cmd := exec.Command(exe, args...)
	null, err := os.OpenFile(os.DevNull, os.O_RDWR, 0)
	if err != nil {
		return err
	}
	defer null.Close()
	cmd.Stdin, cmd.Stdout, cmd.Stderr = null, null, null
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if err := cmd.Start(); err != nil {
		return err
	}
	return cmd.Process.Release()
}
