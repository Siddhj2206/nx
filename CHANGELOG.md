# Changelog

What changed in each release of nx. Written by `dev/release` from the
commit history (git-cliff, `cliff.toml`); edit the commits, not this file.

## [1.1.1] - 2026-11-29

### Fixes

- The COPR package is nx-bootc, since Fedora's nx-libs replaces any package named nx

## [1.1.0] - 2026-11-29

### Features

- Drop nx migrate and what nx 0.x and early 1.0 left behind
- Refuse unfree tools and drop extra Nix caches
- Drop the prefix backend and nx shell
- Record each fallback nx takes in the journal
- nx generations groups by image, diffs both tiers and shows local times
- Changes refresh expired repo metadata instead of warning about it
- Errors say what failed, why, and the command that fixes it
- nx add --dry-run says when a package can only come with the image
- nx outdated lists what nx upgrade would move, without the network
- List, search, info, status and outdated take --json
- nx which <command> says which packages would give you a command
- nx try runs a nixpkgs tool once without installing it
- nx add completes Fedora package names too
- Tools' man pages and shell completions work
- Changes name the programs still running the files they replaced
- Before a reboot into a new Fedora release, nx names the added COPRs that have no builds for it yet
- When a COPR rotates its key, nx shows the pinned and new fingerprints and the command that trusts it
- nx's background services run sandboxed and nxd keeps only the capabilities it uses
- nx builds as an RPM for COPR, through Packit
- On an image that sets SYSEXT_LEVEL, systemd itself refuses a generation built for another image
- nxd merges through systemd's Varlink interface and runs in its own read-only namespace
- Every change runs in one sandboxed builder as the nx user, and nx 1.0's shared state directory is handed to nx at first boot

### Fixes

- Clearer warnings, nx list columns and missing-argument errors
- Journal metadata mirror fallbacks and whether a local build worked
- nx gc removes what an interrupted build left
- nx sync rebuilds generations an older, known-bad nx built
- A Nix release that changes its log no longer garbles nx's output
- nx sync fails and nx status says so when it can't rebuild an old generation
- A Nix error whose level nx can't read still reaches you
- Reads say when the last metadata refresh failed
- nx add, info and why find a package by any file its repo lists

### Performance

- nx sync re-solves alone only the packages a failed solve involves
- The refresh timer fetches the next nixpkgs release ahead
- Adding or removing a tool no longer re-merges /usr or reloads systemd

## [1.0.1] - 2026-11-20

### Fixes

- Resolve other images against their own rpmdb
- **nx-solv:** Load one rpmdb at a time

## [1.0.0] - 2026-11-20

### Features

- Start nx 1.0 in Rust with nx status
- **cli:** Bring back nx 0.x's output
- **host:** Resolve host-tier packages against the image with libsolv
- **librpm:** Verify and unpack package files with the image's librpm
- **host:** Build generations from the store; add list, why and repo
- **activate:** nxd, polkit and the sysext and prefix backends
- **activate:** Several administrators, and invariant 1 again at activation
- Translate scriptlets and set up services (M4)
- Image upgrade lifecycle (M5)
- Partial re-resolve, recorded sync failures and a testable boot digest
- Switch to the prefix backend when boot's merge fails, and keep skipped packages out of nx add
- The tool tier (M6)
- nx apply, a weekly tool upgrade and desktop notifications
- nx doctor, nx migrate and the image hint for kernel modules
- Shell completions with live values, and man pages
- nx add --without, so --override has one meaning
- nx 1.0, the Rust rebuild (#5)

### Fixes

- **host:** Retry transient download failures and blame a skipped repo
- **host:** Read metadata from the cache and keep search in step with add
- **host:** Close the M2 review findings
- **activate:** Close the M3 review findings
- **activate:** Treat a symlink to /dev/null as no unit, and document M4's limits
- Close the M5 review findings
- Close the review findings on partial re-resolve
- Settle leaves placeholders and forced sysext alone, and records before unlinking
- Close the M6 review findings
- Close the remaining M6 review findings
- Close the review findings on the one-source refactor
- Refuse a tool package whose every command already exists
- Close the first four findings of the 1.0 audit
- Merge root's copy of a generation, not the builder's files
- Pin repo keys by content, named from the lockfile
- Stream downloads, read mirrorlists, quieter notify, more dry runs

## [0.2.0] - 2026-11-17

### Features

- **add:** Warn when an earlier PATH entry shadows a new command

## [0.1.0] - 2026-11-16

### Features

- nx in Go, a Homebrew-style front end to a Nix profile
