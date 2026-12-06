# nx

A fast, unprivileged `nixpkgs-unstable` package manager for [Mercury](https://github.com/Siddhj2206/mercury).

`nx` installs prebuilt binary closures directly from `cache.nixos.org` — no Nix daemon, no reboots, no containers — for both daily CLI tools and C/Rust/gamedev libraries.

```sh
nx add ripgrep fd jq
nx add libxkbcommon sdl3 shaderc
cargo build   # finds headers + .pc files + rpath immediately
```

## Commands

```
nx add <pkg>…        install packages (instant, no reboot)
nx remove <pkg>…     remove packages
nx upgrade           refresh nixpkgs-unstable catalog and upgrade packages
nx rollback [N]      switch back to an earlier generation
nx search <query>    search the nixpkgs-unstable catalog
nx list              list installed packages
nx info <pkg>        show package details
nx generations       list profile generations
nx gc                remove old generations and unreferenced store paths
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
