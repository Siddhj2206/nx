# nx

A fast, unprivileged `nixpkgs-unstable` package manager for [Mercury](https://github.com/projectsolstice/mercury).

`nx` installs prebuilt binary closures directly from `cache.nixos.org` — no Nix daemon, no reboots, no containers — for both daily CLI tools and C/Rust/gamedev libraries.

```sh
nx add ripgrep fd jq
nx add libxkbcommon sdl3 shaderc
cargo build
```

Keep `nx` and `nx-shim` together and source `shell/nx.sh` from your shell
startup file. The store at `/nix/store` must be writable by your user.
Profile state defaults to `$XDG_DATA_HOME/nx` or `~/.local/share/nx` and
can be overridden with `NX_DATA_DIR`. Set `NX_CATALOG_URL` to use a
different catalog.

`--store` and `NX_STORE` let you fetch and inspect profiles in test
directories. Running cached binaries through `nx-shim` requires the
canonical `/nix/store` paths embedded in those binaries.

`shell/nx.sh` exports `PKG_CONFIG_PATH`, `CPATH`, and link-time `LD_RUN_PATH`
(never `LD_LIBRARY_PATH`), so `cargo build`, `cc`, `cmake`, and `meson` find
headers, `.pc` files, and runtime rpaths automatically without affecting
Mercury's host desktop binaries.

## Commands

```
nx add <pkg>…        install packages (aliases: i, install)
nx remove <pkg>…     remove packages (aliases: rm, uninstall)
nx upgrade           refresh nixpkgs-unstable catalog & upgrade (aliases: up, update)
nx preinstall        install packages declared in preinstall.d/*.toml lists
nx rollback [N]      switch back to an earlier generation
nx search <query>    search nixpkgs-unstable (aliases: s, find)
nx list              list installed packages (alias: ls)
nx info <pkg>        show package details
nx generations       list profile generations (aliases: history, gen)
nx gc                keep the latest three generations and the active one
```

## How it works

1. A daily GitHub Actions job evaluates `nixpkgs-unstable` (`x86_64-linux`) and publishes a compressed catalog of cached packages (binaries + `dev` outputs).
2. `nx` fetches `.narinfo` closures in parallel, verifies Ed25519 signatures against `cache.nixos.org-1` plus `FileHash` and `NarHash`, and unpacks NARs atomically into `/nix/store`.
3. Each change writes a new generation under `~/.local/share/nx/generations/<N>` and flips `~/.local/share/nx/current` atomically:
   - `bin/` exposes binaries through `nx-shim` (preserving host `TERMINFO_DIRS` for Ghostty, never hijacking `/usr/bin`).
   - `include/` and `lib/pkgconfig/` expose headers and rewritten `.pc` files with `-Wl,-rpath` so `pkg-config` and `cargo build` just work without touching `LD_LIBRARY_PATH` or shadowing Mercury's host glibc/Mesa/Vulkan drivers.

See [ROADMAP.md](ROADMAP.md) for architecture details and milestones.

## Building

```sh
cargo build --release
cargo test
```
