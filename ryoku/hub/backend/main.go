// redku-hub is the Go backend for the Redku Settings GUI. The Quickshell front end
// (qs -c hub) shells out to it the same way the rest of the desktop talks to
// redku-shell: a subcommand prints data on stdout or mutates persisted state.
//
//	redku-hub keybinds            print the keybind legend as JSON
//	redku-hub config get <key>    print a stored config value
//	redku-hub config set <k> <v>  persist a config value (TOML)
package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
)

func main() {
	args := os.Args[1:]
	if len(args) == 0 {
		usage()
		os.Exit(2)
	}

	switch args[0] {
	case "keybinds":
		b, err := json.Marshal(keybinds())
		if err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
		os.Stdout.Write(b)
		fmt.Println()
	case "apps":
		if err := printApps(); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
		fmt.Println()
	case "config":
		if err := runConfig(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "shell":
		if err := runShellPref(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "desktop":
		if err := runDesktop(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "wm":
		if err := runWm(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "outputs":
		if err := runOutputs(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "lock":
		if err := runLock(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "gpu":
		if err := runGpu(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "cpu":
		if err := runCpu(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "lighting":
		if err := runLighting(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "rice":
		if err := runRice(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "starship":
		if err := runStarship(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "profile":
		if err := runProfile(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "matugen":
		if err := runMatugenCmd(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "reload-cover":
		if err := runReloadCover(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "palette-bridge":
		if err := runPaletteBridge(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "clipboard":
		if err := runClipboard(args[1:]); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			os.Exit(1)
		}
	case "wifi":
		if err := runWifi(args[1:], os.Stdin); err != nil {
			fmt.Fprintln(os.Stderr, "redku-hub:", err)
			if errors.Is(err, errDaemonDown) || errors.Is(err, errJoinNotRun) {
				os.Exit(wifiExitDaemonDown)
			}
			os.Exit(1)
		}
	default:
		usage()
		os.Exit(2)
	}
}

func runConfig(args []string) error {
	if len(args) == 0 {
		return fmt.Errorf("config needs get|set")
	}
	switch args[0] {
	case "get":
		if len(args) < 2 {
			return fmt.Errorf("config get needs a key")
		}
		v, ok := configGet(args[1])
		if !ok {
			return fmt.Errorf("unknown config key: %s", args[1])
		}
		fmt.Println(v)
		return nil
	case "set":
		if len(args) < 3 {
			return fmt.Errorf("config set needs a key and value")
		}
		return configSet(args[1], args[2])
	default:
		return fmt.Errorf("config needs get|set")
	}
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage:")
	fmt.Fprintln(os.Stderr, "  redku-hub keybinds")
	fmt.Fprintln(os.Stderr, "  redku-hub config get <key>")
	fmt.Fprintln(os.Stderr, "  redku-hub config set <key> <value>")
	fmt.Fprintln(os.Stderr, "  redku-hub shell get|set|loaders <fish|bash|zsh>")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop get|defaults|cursors|icons|layouts")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop icon-theme [set <theme>|apply]")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop variants <layout>")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop save|preview <json>")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop restore")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop set-rebind <default> <chosen>")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop plugins list")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop plugins rebuild [--all|--stale] [--checkout <dir>] [<id>...]")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop plugins add [--inspect] <git-url> [<plugin>...]")
	fmt.Fprintln(os.Stderr, "  redku-hub desktop plugins remove <id>")
	fmt.Fprintln(os.Stderr, "  redku-hub wifi connect <ssid>   (passphrase on stdin)")
	fmt.Fprintln(os.Stderr, "  redku-hub wm list")
	fmt.Fprintln(os.Stderr, "  redku-hub wm preview <name>")
	fmt.Fprintln(os.Stderr, "  redku-hub outputs [list]")
	fmt.Fprintln(os.Stderr, "  redku-hub outputs apply <json>")
	fmt.Fprintln(os.Stderr, "  redku-hub outputs profiles")
	fmt.Fprintln(os.Stderr, "  redku-hub outputs save <name> <json>")
	fmt.Fprintln(os.Stderr, "  redku-hub outputs load|rm <name>")
	fmt.Fprintln(os.Stderr, "  redku-hub lock list")
	fmt.Fprintln(os.Stderr, "  redku-hub lock set <slug>")
	fmt.Fprintln(os.Stderr, "  redku-hub gpu caps|mode")
	fmt.Fprintln(os.Stderr, "  redku-hub gpu tune caps|get")
	fmt.Fprintln(os.Stderr, "  redku-hub gpu tune set <gpu> <id> <value>")
	fmt.Fprintln(os.Stderr, "  redku-hub gpu tune reset [<gpu>]")
	fmt.Fprintln(os.Stderr, "  redku-hub cpu caps [<profile>]")
	fmt.Fprintln(os.Stderr, "  redku-hub cpu active")
	fmt.Fprintln(os.Stderr, "  redku-hub cpu set <scope> <id> <value>")
	fmt.Fprintln(os.Stderr, "  redku-hub lighting state|scan|enable|disable|apply")
	fmt.Fprintln(os.Stderr, "  redku-hub lighting set <device> <json>")
	fmt.Fprintln(os.Stderr, "  redku-hub lighting follow <device>|--all on|off")
	fmt.Fprintln(os.Stderr, "  redku-hub lighting accent [#RRGGBB]")
	fmt.Fprintln(os.Stderr, "  redku-hub lighting save|release <device>")
	fmt.Fprintln(os.Stderr, "  redku-hub palette-bridge status|install|service|integration|doctor [<source>]")
	fmt.Fprintln(os.Stderr, "  redku-hub rice list|preflight|capture|apply|restore|save|fork|delete|import|setwall|files|export")
	fmt.Fprintln(os.Stderr, "  redku-hub rice capture [--force] <name> [all|layer ...]")
	fmt.Fprintln(os.Stderr, "  redku-hub starship list|get|set <layout>|palette <fixed|wallpaper>")
	fmt.Fprintln(os.Stderr, "  redku-hub reload-cover import <path>")
	fmt.Fprintln(os.Stderr, "  redku-hub reload-cover prune [<managed-path>]")
	fmt.Fprintln(os.Stderr, "  redku-hub clipboard stats|prune")
}
