package main

// The one privileged path every Hub page uses: a redku-host verb run as root
// through pkexec's polkit prompt.

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strings"
)

// privileged runs a redku-host verb as root through pkexec, so the polkit agent
// asks for the password the way every other privileged Hub action does. Its
// output goes to stderr: stdout is the page's JSON channel.
func privileged(args ...string) error {
	cmd := exec.Command("pkexec", append([]string{"redku-host"}, args...)...)
	cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
	if err := cmd.Run(); err != nil {
		var exit *exec.ExitError
		if errors.As(err, &exit) && (exit.ExitCode() == 126 || exit.ExitCode() == 127) {
			return fmt.Errorf("the password prompt was dismissed")
		}
		return fmt.Errorf("redku-host %s: %w", strings.Join(args, " "), err)
	}
	return nil
}
