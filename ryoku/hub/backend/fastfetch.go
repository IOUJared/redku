package main

// The fastfetch readout, read and rewritten by the rice capture and apply path.
// config.jsonc stays the source of truth (user-owned, hand-editable, seed-once);
// this reads it into a small model, normalises the shipped modules, and points
// the emblem at a rice asset. The Hub no longer edits the readout itself.

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"
)

// fixed brand palette used by the custom-line templates, matching the shipped
// config.jsonc. only the accent is user-facing (it also drives display.color).
const (
	ffTan              = "143;135;112"
	ffBright           = "243;237;225"
	ffDim              = "58;46;36"
	ffAccent           = "226;52;42"
	ffPaletteFixed     = "fixed"
	ffPaletteWallpaper = "wallpaper"
	ffBaseOSToken      = "{$RYOKU_BASE_OS}"
)

var (
	ffAnsiRe         = regexp.MustCompile("\x1b\\[[0-9;]*m")
	ffTanRe          = regexp.MustCompile("\x1b\\[38;2;" + regexp.QuoteMeta(ffTan) + "m(.*?)\x1b\\[0m")
	ffLabelRe        = regexp.MustCompile("\x1b\\[1;38;2;" + regexp.QuoteMeta(ffBright) + "m(.*?)\x1b\\[0m")
	ffKeysColor      = regexp.MustCompile(`(?:38;2;)?([0-9]+;[0-9]+;[0-9]+)`)
	ffHexColor       = regexp.MustCompile(`^#[0-9A-Fa-f]{6}$`)
	ffTrueColorRe    = regexp.MustCompile("\x1b\\[((?:1;)?)38;2;([0-9]+;[0-9]+;[0-9]+)m")
	ffRecolorLineRe  = regexp.MustCompile(`(?m)^[\t ]*//[\t ]*ryoku:recolor[\t ]+([^\r\n]+)`)
	ffRendererLineRe = regexp.MustCompile(`(?m)^//[\t ]*ryoku:renderer[\t ]+(\S+)[\t ]*$`)
	ffRecolorPairRe  = regexp.MustCompile(`([A-Za-z][A-Za-z0-9_-]*)=([A-Za-z][A-Za-z0-9_-]*)`)
	// ffSlotTrueColorRe matches a rice's inline fastfetch colour placeholder
	// "{#38;2;R;G;B}", whose R;G;B is a fixed brand tone baked into the format
	// (fastfetch resolves it to literal ANSI). The wallpaper pass rewrites the
	// ones that name a palette role.
	ffSlotTrueColorRe = regexp.MustCompile(`\{#((?:1;)?38;2;)([0-9]+;[0-9]+;[0-9]+)\}`)
)

func ffRendererLine(config []byte) string {
	if match := ffRendererLineRe.FindSubmatch(config); match != nil {
		return string(match[1])
	}
	return ""
}

func ffRecolorLine(config []byte) string {
	if match := ffRecolorLineRe.FindSubmatch(config); match != nil {
		return strings.TrimSpace(string(match[1]))
	}
	return ""
}

func ffWithMarkers(config []byte, renderer, recolor string) []byte {
	var head []byte
	if renderer != "" {
		head = append(head, "// ryoku:renderer "+renderer+"\n"...)
	}
	if recolor != "" {
		head = append(head, "// ryoku:recolor "+recolor+"\n"...)
	}
	return append(head, config...)
}

func ffBaseOS() string {
	if base, ok := os.LookupEnv("RYOKU_BASE_OS"); ok {
		return base
	}
	out, err := exec.Command("ryoku-base-os").Output()
	if err != nil {
		return "Linux"
	}
	if base := strings.TrimSpace(string(out)); base != "" {
		return base
	}
	return "Linux"
}

func fastfetchDir() string {
	base := os.Getenv("XDG_CONFIG_HOME")
	if base == "" {
		base = filepath.Join(os.Getenv("HOME"), ".config")
	}
	return filepath.Join(base, "fastfetch")
}

func fastfetchConfigPath() string { return filepath.Join(fastfetchDir(), "config.jsonc") }

func fastfetchPalettePath() string {
	return filepath.Join(cacheHome(), "ryoku", "colors.json")
}

func fastfetchPaletteStatePath() string {
	return filepath.Join(filepath.Dir(fastfetchDir()), "ryoku", "fastfetch.json")
}

// stripJSONC removes // line and /* */ block comments from a JSONC document,
// leaving comment-like text inside string literals (a $schema URL) intact so
// encoding/json can parse the rest.
func stripJSONC(b []byte) []byte {
	out := make([]byte, 0, len(b))
	inStr, esc, inLine, inBlock, skip := false, false, false, false, false
	for i := range b {
		if skip {
			skip = false
			continue
		}
		c := b[i]
		var next byte
		if i+1 < len(b) {
			next = b[i+1]
		}
		switch {
		case inLine:
			if c == '\n' {
				inLine = false
				out = append(out, c)
			}
		case inBlock:
			if c == '*' && next == '/' {
				inBlock = false
				skip = true
			}
		case inStr:
			out = append(out, c)
			switch {
			case esc:
				esc = false
			case c == '\\':
				esc = true
			case c == '"':
				inStr = false
			}
		case c == '"':
			inStr = true
			out = append(out, c)
		case c == '/' && next == '/':
			inLine = true
			skip = true
		case c == '/' && next == '*':
			inBlock = true
			skip = true
		default:
			out = append(out, c)
		}
	}
	return out
}

// ffLogo carries the emblem's whole cell box. Padding is three values because
// fastfetch treats them differently: left and right shift the emblem and the
// readout sideways, while top pushes the emblem down and leaves the text where
// it is. The Hub preview draws from these same numbers, so a config and its
// preview cannot drift apart.
type ffLogo struct {
	Kind         string `json:"kind"` // image | ascii | builtin | none
	Source       string `json:"source"`
	Width        int    `json:"width"`
	Height       int    `json:"height"`
	Padding      int    `json:"padding"` // left, the one the UI exposes
	PaddingRight int    `json:"paddingRight"`
	PaddingTop   int    `json:"paddingTop"`
	// Dither is on when Source names a baked 1-bit sibling; it rides the source
	// name, never a key in config.jsonc, so fastfetch never sees an unknown field.
	Dither bool `json:"dither"`
}

// ffRow keeps raw modules intact. Taglines also keep their stored text so the
// base-OS token survives an unchanged Hub save while Text remains suitable for
// display; TextEdited distinguishes a user replacement from that display copy.
type ffRow struct {
	Kind       string          `json:"kind"` // title|tagline|header|module|break|colors|raw
	Enabled    bool            `json:"enabled"`
	Label      string          `json:"label,omitempty"`
	Module     string          `json:"module,omitempty"`
	Key        string          `json:"key,omitempty"`
	Text       string          `json:"text,omitempty"`
	StoredText string          `json:"storedText,omitempty"`
	TextEdited bool            `json:"textEdited,omitempty"`
	Raw        json.RawMessage `json:"raw,omitempty"`
}

type ffModel struct {
	Logo     ffLogo          `json:"logo"`
	Accent   string          `json:"accent"`
	Palette  string          `json:"palette"`
	Renderer string          `json:"renderer,omitempty"`
	Recolor  string          `json:"recolor,omitempty"`
	Rows     []ffRow         `json:"rows"`
	Display  json.RawMessage `json:"display,omitempty"`
	Schema   string          `json:"schema,omitempty"`
}

type ffPalette struct {
	Keys    string
	Title   string
	Muted   string
	Section string
	Rule    string
	Percent struct {
		Green  string
		Yellow string
		Red    string
	}
	Roles map[string]string
}

type ffPaletteState struct {
	Palette string `json:"palette"`
}

func ffPaletteMode(mode string) string {
	if mode == ffPaletteWallpaper {
		return ffPaletteWallpaper
	}
	return ffPaletteFixed
}

// readFastfetchPaletteMode: the readout follows the wallpaper palette by
// default, so a fresh box tints with the theme instead of the fixed brand
// red. A box whose palette file has never rendered (first boot, before
// matugen's first pass) or holds invalid colours falls back to the fixed
// brand palette, which is exactly what the shipped config draws.
func readFastfetchPaletteMode() string {
	b, err := os.ReadFile(fastfetchPaletteStatePath())
	if err == nil {
		var state ffPaletteState
		if json.Unmarshal(b, &state) == nil {
			return ffPaletteMode(state.Palette)
		}
	}
	if _, err := loadFastfetchPalette(); err != nil {
		return ffPaletteFixed
	}
	return ffPaletteWallpaper
}

func ffHexRGB(value string) (string, bool) {
	if !ffHexColor.MatchString(value) {
		return "", false
	}
	r, _ := strconv.ParseUint(value[1:3], 16, 8)
	g, _ := strconv.ParseUint(value[3:5], 16, 8)
	b, _ := strconv.ParseUint(value[5:7], 16, 8)
	return fmt.Sprintf("%d;%d;%d", r, g, b), true
}

func loadFastfetchPalette() (ffPalette, error) {
	var palette ffPalette
	b, err := os.ReadFile(fastfetchPalettePath())
	if err != nil {
		return palette, fmt.Errorf("read Fastfetch wallpaper palette: %w", err)
	}
	var roles map[string]string
	if err := json.Unmarshal(b, &roles); err != nil {
		return palette, fmt.Errorf("parse Fastfetch wallpaper palette: %w", err)
	}
	for name, value := range roles {
		if _, ok := ffHexRGB(value); !ok {
			return ffPalette{}, fmt.Errorf("Fastfetch wallpaper palette has invalid %s colour", name)
		}
	}
	pick := func(names ...string) (string, error) {
		for _, name := range names {
			if rgb, ok := ffHexRGB(roles[name]); ok {
				return rgb, nil
			}
		}
		return "", fmt.Errorf("Fastfetch wallpaper palette is missing %s", names[0])
	}
	if palette.Keys, err = pick("primary", "color4", "foreground"); err != nil {
		return ffPalette{}, err
	}
	if palette.Title, err = pick("foreground", "onSurface", "color15", "color7"); err != nil {
		return ffPalette{}, err
	}
	if palette.Muted, err = pick("onSurfaceVariant", "color8", "foreground"); err != nil {
		return ffPalette{}, err
	}
	if palette.Section, err = pick("primary", "color4", "foreground"); err != nil {
		return ffPalette{}, err
	}
	if palette.Rule, err = pick("outlineVariant", "color0", "background"); err != nil {
		return ffPalette{}, err
	}
	if palette.Percent.Green, err = pick("tertiary", "color2", "primary"); err != nil {
		return ffPalette{}, err
	}
	if palette.Percent.Yellow, err = pick("secondary", "color3", "primary"); err != nil {
		return ffPalette{}, err
	}
	if palette.Percent.Red, err = pick("error", "color1", "primary"); err != nil {
		return ffPalette{}, err
	}
	palette.Roles = roles
	return palette, nil
}

func loadFastfetch() (ffModel, error) {
	raw, err := os.ReadFile(fastfetchConfigPath())
	if err != nil {
		m := defaultFastfetchModel()
		m.Palette = readFastfetchPaletteMode()
		return m, nil
	}
	var doc struct {
		Schema  string            `json:"$schema"`
		Logo    map[string]any    `json:"logo"`
		Display json.RawMessage   `json:"display"`
		Modules []json.RawMessage `json:"modules"`
	}
	if err := json.Unmarshal(stripJSONC(raw), &doc); err != nil {
		return ffModel{}, fmt.Errorf("parse config.jsonc: %w", err)
	}
	m := ffModel{Schema: doc.Schema, Display: doc.Display, Accent: ffDisplayAccent(doc.Display), Palette: readFastfetchPaletteMode(), Logo: ffNormalizeLogo(doc.Logo), Renderer: ffRendererLine(raw), Recolor: ffRecolorLine(raw)}
	baseOS := ffBaseOS()
	for _, rm := range doc.Modules {
		m.Rows = append(m.Rows, ffNormalizeModule(rm, baseOS))
	}
	return m, nil
}

func ffNormalizeLogo(l map[string]any) ffLogo {
	out := ffLogo{Kind: "none", Width: 28, Height: 14, Padding: 3, PaddingRight: 5, PaddingTop: 5}
	if l == nil {
		return out
	}
	t, _ := l["type"].(string)
	switch t {
	case "kitty", "kitty-direct", "kitty-icat", "chafa", "sixel", "iterm", "raw":
		out.Kind = "image"
	case "file", "file-raw", "data", "data-raw":
		out.Kind = "ascii"
	case "builtin", "small":
		out.Kind = "builtin"
	default:
		out.Kind = "none"
	}
	if s, ok := l["source"].(string); ok {
		out.Source = s
	}
	if w, ok := l["width"].(float64); ok {
		out.Width = int(w)
	}
	if h, ok := l["height"].(float64); ok {
		out.Height = int(h)
	}
	switch p := l["padding"].(type) {
	case float64:
		out.Padding = int(p)
	case map[string]any:
		if v, ok := p["left"].(float64); ok {
			out.Padding = int(v)
		}
		if v, ok := p["right"].(float64); ok {
			out.PaddingRight = int(v)
		}
		if v, ok := p["top"].(float64); ok {
			out.PaddingTop = int(v)
		}
	}
	out.Dither = ffIsDithered(out.Source)
	return out
}

func ffNormalizeModule(rm json.RawMessage, baseOS string) ffRow {
	s := strings.TrimSpace(string(rm))
	if strings.HasPrefix(s, "\"") { // a bare string module ("break")
		var str string
		_ = json.Unmarshal(rm, &str)
		return ffRow{Kind: "break", Enabled: true, Label: "Spacer", Raw: rm}
	}
	var obj struct {
		Type   string `json:"type"`
		Key    string `json:"key"`
		Format string `json:"format"`
	}
	_ = json.Unmarshal(rm, &obj)
	switch obj.Type {
	case "title":
		return ffRow{Kind: "title", Enabled: true, Label: "Host / user", Raw: rm}
	case "custom":
		if strings.Contains(ffStripAnsi(obj.Format), "─") {
			return ffRow{Kind: "header", Enabled: true, Text: ffHeaderLabel(obj.Format), Label: "Section header", Raw: rm}
		}
		text := ffTaglineText(obj.Format)
		return ffRow{
			Kind: "tagline", Enabled: true, Text: strings.ReplaceAll(text, ffBaseOSToken, baseOS),
			StoredText: text, Label: "Tagline", Raw: rm,
		}
	case "colors":
		return ffRow{Kind: "colors", Enabled: true, Label: "Colour swatches", Raw: rm}
	default:
		label := obj.Key
		if label == "" {
			label = ffTitleCase(obj.Type)
		}
		return ffRow{Kind: "module", Enabled: true, Module: obj.Type, Key: obj.Key, Label: label, Raw: rm}
	}
}

func ffStripAnsi(s string) string { return ffAnsiRe.ReplaceAllString(s, "") }

func ffTaglineText(format string) string {
	if mm := ffTanRe.FindStringSubmatch(format); mm != nil {
		return mm[1]
	}
	return strings.TrimSpace(strings.TrimPrefix(strings.TrimSpace(ffStripAnsi(format)), "■"))
}

func ffHeaderLabel(format string) string {
	if mm := ffLabelRe.FindStringSubmatch(format); mm != nil {
		return mm[1]
	}
	return strings.TrimSpace(strings.Trim(ffStripAnsi(format), "─ "))
}

// ffDisplayAccent lifts the "R;G;B" of the readout keys out of the display block,
// so the templates and a colour picker share one accent. Defaults to the brand
// vermilion when the block is missing or unparseable.
func ffDisplayAccent(display json.RawMessage) string {
	if len(display) == 0 {
		return ffAccent
	}
	var d struct {
		Color json.RawMessage `json:"color"`
	}
	if json.Unmarshal(display, &d) != nil {
		return ffAccent
	}
	var keys string
	var cobj struct {
		Keys string `json:"keys"`
	}
	if json.Unmarshal(d.Color, &cobj) == nil && cobj.Keys != "" {
		keys = cobj.Keys
	} else {
		_ = json.Unmarshal(d.Color, &keys)
	}
	if mm := ffKeysColor.FindStringSubmatch(keys); mm != nil {
		return mm[1]
	}
	return ffAccent
}

type ffOutLogo struct {
	Type    string         `json:"type"`
	Source  string         `json:"source,omitempty"`
	Width   int            `json:"width,omitempty"`
	Height  int            `json:"height,omitempty"`
	Padding map[string]int `json:"padding,omitempty"`
}

type ffOutConfig struct {
	Schema  string            `json:"$schema,omitempty"`
	Logo    ffOutLogo         `json:"logo"`
	Display json.RawMessage   `json:"display,omitempty"`
	Modules []json.RawMessage `json:"modules"`
}

func buildFastfetch(m ffModel) ([]byte, error) {
	accent := m.Accent
	if ffKeysColor.FindStringSubmatch(accent) == nil {
		accent = ffAccent
	}
	var mods []json.RawMessage
	for _, r := range m.Rows {
		if !r.Enabled {
			continue
		}
		rm, err := ffBuildRow(r, accent)
		if err != nil {
			return nil, err
		}
		if rm != nil {
			mods = append(mods, rm)
		}
	}
	out := ffOutConfig{Schema: m.Schema, Display: ffApplyAccentToDisplay(m.Display, accent), Modules: mods, Logo: ffBuildLogo(m.Logo)}
	b, err := json.MarshalIndent(out, "", "  ")
	if err != nil {
		return nil, err
	}
	return ffWithMarkers(append(b, '\n'), m.Renderer, m.Recolor), nil
}

// ffApplyAccentToDisplay writes the accent into display.color.keys so the key
// labels match the accent the custom-line templates use, and so a saved accent
// reloads (get reads it back from here). Other display fields are preserved.
func ffApplyAccentToDisplay(display json.RawMessage, accent string) json.RawMessage {
	var d map[string]any
	if len(display) == 0 || json.Unmarshal(display, &d) != nil {
		d = map[string]any{}
	}
	color, _ := d["color"].(map[string]any)
	if color == nil {
		color = map[string]any{}
	}
	color["keys"] = "38;2;" + accent
	d["color"] = color
	b, err := json.Marshal(d)
	if err != nil {
		return display
	}
	return b
}

func ffBuildLogo(l ffLogo) ffOutLogo {
	out := ffOutLogo{Width: l.Width, Height: l.Height}
	switch l.Kind {
	case "image":
		out.Type = "kitty-direct"
		out.Source = l.Source
	case "ascii":
		out.Type = "file"
		out.Source = l.Source
	case "builtin":
		out.Type = "builtin"
		out.Width, out.Height = 0, 0
	default:
		out.Type = "none"
		out.Width, out.Height = 0, 0
	}
	if out.Type != "none" && out.Type != "builtin" {
		out.Padding = map[string]int{"top": l.PaddingTop, "right": l.PaddingRight, "left": l.Padding}
	}
	return out
}

func ffBuildRow(r ffRow, accent string) (json.RawMessage, error) {
	switch r.Kind {
	case "break":
		if len(r.Raw) > 0 {
			return r.Raw, nil
		}
		return json.RawMessage(`"break"`), nil
	case "tagline":
		return ffCustomModule(ffTaglineFormat(accent, ffTaglineBuildText(r))), nil
	case "header":
		return ffCustomModule(ffHeaderFormat(accent, r.Text)), nil
	case "module":
		// start from the original object so extras (detectionMethod, echo text)
		// survive, then apply the edited key.
		obj := map[string]any{}
		if len(r.Raw) > 0 {
			_ = json.Unmarshal(r.Raw, &obj)
		}
		if obj["type"] == nil {
			obj["type"] = r.Module
		}
		if r.Key != "" {
			obj["key"] = r.Key
		}
		return json.Marshal(obj)
	default: // title, colors, raw: verbatim
		if len(r.Raw) > 0 {
			return r.Raw, nil
		}
		return nil, nil
	}
}

func ffCustomModule(format string) json.RawMessage {
	b, _ := json.Marshal(map[string]string{"type": "custom", "format": format})
	return b
}

func ffTaglineBuildText(r ffRow) string {
	if !r.TextEdited && r.StoredText != "" {
		return r.StoredText
	}
	return r.Text
}

func ffTaglineFormat(accent, text string) string {
	return ffTaglineStyled(accent, ffTan, text)
}

func ffTaglineStyled(section, muted, text string) string {
	return "\x1b[38;2;" + section + "m■\x1b[0m \x1b[38;2;" + muted + "m" + text + "\x1b[0m"
}

func ffHeaderFormat(accent, label string) string {
	return ffHeaderStyled(accent, ffBright, ffDim, label)
}

func ffHeaderStyled(section, title, ruleColor, label string) string {
	n := 32 - utf8.RuneCountInString(label)
	if n < 4 {
		n = 4
	}
	rule := strings.Repeat("─", n)
	return "\x1b[38;2;" + section + "m──\x1b[0m \x1b[1;38;2;" + title + "m" + label + "\x1b[0m \x1b[38;2;" + ruleColor + "m" + rule + "\x1b[0m"
}

// importFastfetchLogo copies a chosen logo into the fastfetch config dir so it is
// self-contained (survives moving the original), rasterizing an SVG to PNG since
// fastfetch has no SVG type. Prints the resulting path for the logo source.
func importFastfetchLogo(src string) (string, error) {
	src = ffExpandTilde(strings.TrimPrefix(src, "file://"))
	if _, err := os.Stat(src); err != nil {
		return "", fmt.Errorf("logo not found: %s", src)
	}
	dir := fastfetchDir()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return "", err
	}
	if strings.EqualFold(filepath.Ext(src), ".svg") {
		out := filepath.Join(dir, "ryoku-logo.png")
		if err := ffRasterizeSVG(src, out); err != nil {
			return "", err
		}
		return out, nil
	}
	dst := filepath.Join(dir, "ryoku-logo"+strings.ToLower(filepath.Ext(src)))
	if err := ffCopyFile(src, dst); err != nil {
		return "", err
	}
	return dst, nil
}

// The bake appends this to the whole source name, so trimming it always recovers
// the exact original path whatever the extension, and a source that already ends
// in it is known to be baked (so a re-bake is a no-op, not a double bake).
const ffDitherSuffix = ".1bit.png"

func ffIsDithered(source string) bool { return strings.HasSuffix(source, ffDitherSuffix) }

// applyFastfetchEmblem installs src as the readout's emblem the way the Hub's
// import does: copied to ryoku-logo.<ext> in the fastfetch dir, a user-owned
// name no package ships, and config.jsonc repointed at it. It returns the
// stored source. A rice used to copy its emblem over the SHIPPED
// fastfetch-emblem.png instead, which `ryoku materialize` re-lays on every
// update, so the rice's logo reset to the brand mark each time (docs/updates.md:
// never write into a shipped path).
func applyFastfetchEmblem(src string) (string, error) {
	p, err := importFastfetchLogo(src)
	if err != nil {
		return "", err
	}
	m, err := loadFastfetch()
	if err != nil {
		m = defaultFastfetchModel()
	}
	m.Logo.Kind, m.Logo.Source, m.Logo.Dither = "image", p, false
	b, err := buildFastfetch(m)
	if err != nil {
		return "", err
	}
	return p, atomicWrite(fastfetchConfigPath(), b, 0o644)
}

// fastfetchOnShippedEmblem reports whether the readout draws the package's own
// fastfetch-emblem.png (or nothing Ryoku wrote): the state a rice emblem lands in
// after materialize clobbered it, and the only state `rice emblem` repairs.
func fastfetchOnShippedEmblem() bool {
	m, err := loadFastfetch()
	if err != nil {
		return true
	}
	if m.Logo.Kind != "image" || m.Logo.Source == "" {
		return true
	}
	return filepath.Base(ffExpandTilde(m.Logo.Source)) == "fastfetch-emblem.png"
}

func ffRasterizeSVG(src, out string) error {
	if _, err := exec.LookPath("rsvg-convert"); err == nil {
		return exec.Command("rsvg-convert", "-w", "512", "-h", "512", "-o", out, src).Run()
	}
	if _, err := exec.LookPath("magick"); err == nil {
		return exec.Command("magick", "-background", "none", "-density", "384", src, "-resize", "512x512", out).Run()
	}
	if _, err := exec.LookPath("convert"); err == nil {
		return exec.Command("convert", "-background", "none", "-density", "384", src, "-resize", "512x512", out).Run()
	}
	return fmt.Errorf("no SVG rasterizer found (install librsvg or imagemagick)")
}

func ffCopyFile(src, dst string) error {
	b, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	return atomicWrite(dst, b, 0o644)
}

func ffExpandTilde(p string) string {
	if p == "~" {
		return os.Getenv("HOME")
	}
	if strings.HasPrefix(p, "~/") {
		return filepath.Join(os.Getenv("HOME"), p[2:])
	}
	return p
}

func ffTitleCase(s string) string {
	if s == "" {
		return s
	}
	return strings.ToUpper(s[:1]) + s[1:]
}

// defaultFastfetchModel: a minimal readout for a box with no config.jsonc yet, so
// the section is never empty. materialize seeds the real one on install.
func defaultFastfetchModel() ffModel {
	mk := func(t, k string) ffRow {
		raw, _ := json.Marshal(map[string]string{"type": t, "key": k})
		return ffRow{Kind: "module", Enabled: true, Module: t, Key: k, Label: k, Raw: raw}
	}
	return ffModel{
		Accent:  ffAccent,
		Palette: ffPaletteFixed,
		Logo:    ffLogo{Kind: "builtin", Width: 28, Height: 14, Padding: 3},
		Rows: []ffRow{
			mk("os", "OS"), mk("kernel", "KERNEL"), mk("cpu", "CPU"),
			mk("memory", "MEMORY"), mk("uptime", "UPTIME"),
		},
	}
}
