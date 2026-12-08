# nx v2 Architecture & Non-Goals

> **Live roadmap & task tracking** live on the **[Project Solstice](https://github.com/orgs/projectsolstice/projects/1)** GitHub Project and [nx Issues](https://github.com/projectsolstice/nx/issues). This document captures `nx` v2's architecture and explicit non-goals rather than a duplicate checklist.

`nx` v2 is a fast, unprivileged package manager for [Mercury](https://github.com/projectsolstice/mercury), backed directly by `nixpkgs-unstable`'s binary cache (`cache.nixos.org`).

**Goal**: Homebrew done right — instant installs, zero reboots, zero Nix daemon, zero custom package maintenance — for both daily CLI tools (`nx add ripgrep`) and C/Rust/gamedev libraries (`nx add libxkbcommon sdl3 shaderc`).

## Architecture (one mechanism)

1. **Daily CI catalog (`nixpkgs-unstable`, `x86_64-linux`)**
   - Evaluates `nixpkgs-unstable` on GitHub Actions, probes `cache.nixos.org`, and publishes a compressed `catalog.json.zst` (attribute name, version, description, `mainProgram`, binary names, runtime output store paths, and optional `dev` output store path).
   - `nixpkgs-unstable` owns all versions and security patches.

2. **Pure-Rust `cache.nixos.org` client (`crates/nx-store`)**
   - Walks `.narinfo` closures in parallel, verifies Ed25519 signatures against `cache.nixos.org-1`, verifies `FileHash` and `NarHash`, and unpacks NARs atomically into `/nix/store` (or configurable `--store` / `$NX_STORE` for tests).
   - No Nix binary, no Nix daemon, no Nix language evaluation at install time.

3. **Atomic user profile (`crates/nx-cli` + `crates/nx-shim`)**
   - State lives under `$XDG_DATA_HOME/nx` (default `~/.local/share/nx`):
     - `manifest.toml` — list of installed package attributes
     - `catalog.json.zst` — cached catalog + metadata
     - `generations/<N>/` — immutable profile tree (`bin/`, `shims/`, `include/`, `lib/pkgconfig/`, `share/`, `lock.toml`)
     - `current` — atomic symlink to `generations/<N>`
   - **Binaries (`bin/`)**: hard-linked `nx-shim` entries pointing to `shims/<name>` (keeps `TERMINFO_DIRS` working for Ghostty, never leaks `LD_LIBRARY_PATH`). Host binaries in `/usr/bin` win by default (`PATH="$PATH:$NX_CURRENT/bin"`).
   - **Dev libraries (`include/`, `lib/pkgconfig/`)**: when a package has a `dev` output, `nx` fetches it automatically, symlinks `include/` and `share/`, and writes rewritten `.pc` files into `lib/pkgconfig/` that append `-Wl,-rpath,<store-lib-dir>` to `Libs:` so `pkg-config` + `cargo build` / `cc` link and run natively without setting `LD_LIBRARY_PATH`.
   - **Host-ABI safety blocklist**: never expose `glibc`, `ld-linux`, `mesa`, `libglvnd`, or `vulkan-loader` in `lib/pkgconfig/` or `include/` so Mercury's host libc and AMD/Mesa Vulkan drivers are never shadowed.

4. **Shell wiring (`shell/nx.sh`)**
   - Sets `PATH` (appended after `/usr/bin`), `PKG_CONFIG_PATH`, `CPATH`, and `XDG_DATA_DIRS` pointing at `~/.local/share/nx/current`.

## Explicit non-goals (do NOT build)

- No Fedora / RPM / `libsolv` / `librpm` / scriptlets / COPR / `.spec` / Packit.
- No root daemon (`nxd`), polkit, `nx-build@.service`, or systemd units.
- No `systemd-sysext`, `confext`, or host `/usr` layering.
- No Nix daemon, Nix flakes, or per-directory environments.
- No containers / Podman / Distrobox orchestration inside `nx`.
- No `aarch64` support (Mercury is `x86_64` only).
