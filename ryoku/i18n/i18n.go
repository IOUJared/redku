// Package i18n is Redku's UI string helper. Redku ships English only: there is
// no language table and no catalog on disk, so T returns the string it was
// given and Tf fills it.
//
// Every Redku surface still wraps the text it displays, which keeps the English
// source string as the key:
//
//	title := i18n.T("Pick a disk")
//	line  := i18n.Tf("formatting %s as btrfs", dev)
//
// The wrappers cost nothing at runtime and keep every call site ready for a
// localized build, without carrying the catalog to get there.
package i18n

import "fmt"

// Lang is the active language code. Redku ships English only.
func Lang() string { return "en" }

// RTL reports whether the active language is written right to left. English is
// left to right, so it is always false and a surface that roots its layout on
// it stays unmirrored.
func RTL() bool { return false }

// T returns a displayed string. English is the only language shipped, so the
// source string is the return value.
func T(s string) string { return s }

// Tf fills a format string with its arguments, after the same pass through T a
// plain string takes.
func Tf(format string, a ...any) string {
	return fmt.Sprintf(T(format), a...)
}

// Use is where a build with catalogs would activate one. Redku ships English
// only, so any code is accepted and ignored, and English stays in force. It
// returns the code in force.
func Use(string) string { return "en" }
