# Changelog

All notable changes to this project are documented in this file.

## 0.1.1 — 2026-11-24

### Fixed

- Include the MIT license text in published packages. The `0.1.0` archive was
  published before the `LICENSE` file was added to the repository; from `0.1.1`
  onward the file is part of the package. (#2, #3)
- Clarify that the MIT license applies to `0.1.0` retroactively and to code
  emitted by the procedural macro, with no additional restrictions. (#3)

### Added

- `cold_for_target_feature` attribute macro, marking a function cold when any
  of the listed target features are enabled.

### Changed

- Move to edition 2021 and declare a minimum supported Rust version of 1.56.
- Remove the `quote` dependency: the crate is now dependency-free.
- Parse attribute arguments as token trees instead of splitting their string
  representation, with clear errors for malformed input.
- Add CI (formatting, Clippy, tests, MSRV check) that also verifies `LICENSE`
  is included in the packaged crate.

## 0.1.0

- Initial release with `cold_for_target_arch`.
