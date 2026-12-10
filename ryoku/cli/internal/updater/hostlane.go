package updater

import (
	"fmt"

	"ryoku-cli/internal/host"
)

func updatePackageManager() host.PackageManager {
	manager, err := host.Default().PackageManager()
	if err != nil {
		return host.Pacman
	}
	return manager
}

func updateInitSystem() host.InitSystem {
	init, err := host.Default().Init()
	if err != nil {
		return host.Systemd
	}
	return init
}

var service = func(args ...string) int {
	return host.Default().Service(args)
}

func serviceError(action string, code int) error {
	if code == host.ExitOK {
		return nil
	}
	return fmt.Errorf("%s: host service exit %d", action, code)
}
