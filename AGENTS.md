# nx

Fast, unprivileged `nixpkgs-unstable` package manager for Mercury (`x86_64-linux`), in Rust. See [ROADMAP.md](ROADMAP.md) for the architecture and explicit non-goals.

## Stack boundaries

- **`nx` (this repo)** — unprivileged user package layer backed by `nixpkgs-unstable` (`cache.nixos.org`). Owns daily CLI tools and C/Rust/gamedev libraries.
- **`mercury` (`../mercury`)** — immutable bootc base OS: kernel, drivers, boot/Secure Boot, systemd services, portals, and core desktop/container plumbing.
- **`triton` (`../triton`)** — graphical desktop/UI layer: shell, panel, launcher, notifications, greeter, lock screen, settings, and system monitor.

## Hard rules

- **Keep it simple and flat**: 3 crates only (`nx-store`, `nx-shim`, `nx-cli`). Do not invent extra crates, traits, daemons, IPC protocols, or plugin systems.
- **No `unsafe`**: `unsafe_code = "deny"` workspace-wide.
- **No `unwrap()` / `expect()` outside tests**: `thiserror` in `nx-store`, `anyhow` + `ui::Problem` in `nx-cli` (clippy denies `unwrap_used` and `expect_used`).
- **No root, no daemon, no Nix binary, no RPM**: `nx` runs purely as the user, fetches verified closures directly from `cache.nixos.org`, and swaps `~/.local/share/nx/current` atomically.
- **Never leak `LD_LIBRARY_PATH`**: binaries run via `nx-shim`; C/Rust dev libraries work via rewritten `.pc` files (`-Wl,-rpath,<store-lib>`) + `PKG_CONFIG_PATH` + `CPATH`.
- **Host-ABI blocklist**: never link `glibc`, `ld-linux`, `mesa`, `libglvnd`, or `vulkan-loader` into `lib/pkgconfig/` or `include/`.
- **Keep the v1 CLI aesthetic**: preserve `ui.rs` / `help.rs` (`› ↑ + - ↓ ⚙ ✓ ! ✗`, two-space indent, `Problem` error rendering, `Ui::plain` tests).
- **Tests run offline & unprivileged**: inject store/state paths and a local HTTP/mock fetcher in tests.

## Gates

Run before every commit:
```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Commits

Conventional Commits (`feat`, `fix`, `chore`, `refactor`, `docs`, `test`) ending with `Assisted-by: <Model> via <Tool>`.
