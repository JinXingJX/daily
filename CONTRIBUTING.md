# Contributing to Daily

Thanks for your interest! Bug reports, docs fixes, and pull requests are welcome. For larger changes, please open an issue first so we can agree on the approach.

## Setup

Follow the [quick start](README.md#quick-start), then make sure everything passes:

```bash
rustup component add --toolchain 1.98.1 rustfmt clippy
npm ci
npm test
cargo +1.98.1 fmt --all --check
cargo +1.98.1 clippy --locked --workspace --all-targets --features daily-app-server/native-plugins -- -D warnings
```

`AGENTS.md` describes the code layout and conventions in more detail (it is also what coding agents read).

## Making changes

- **Keep Rust the source of truth for the protocol.** Shared frame types live in `crates/daily-app-protocol`. Generate the TypeScript SDK method list with `npm run gen:protocol` when changing plugin RPC methods.
- **New desktop command:** declare it in `desktop_commands!` (`crates/daily-desktop-runtime/src/runtime/mod.rs`) and keep the handler thin; put desktop logic in `daily-desktop-runtime` and reusable agent execution in `daily-agent-core`.
- **New plugin RPC method:** see [docs/plugin-development.md](docs/plugin-development.md#adding-a-host-api-method).
- **Security-sensitive code** such as paths, network, protocol frames or settings scopes needs a regression test at the lowest layer that enforces the rule. See [SECURITY.md](SECURITY.md).
- **Tests:** Rust unit tests live next to the code. The sidecar protocol integration test and macOS text test live in their crates’ `tests/` directories.

## Style

- TypeScript SDK: strict mode and two-space indentation.
- Rust: `rustfmt` defaults and warning-free Clippy.
- Comments explain why, not what.

## Commits and pull requests

- Use short imperative commit subjects, optionally prefixed: `feat:`, `fix:`, `refactor:`, `docs:`, `chore:`.
- A pull request should describe the behavior change, list the commands you ran, link related issues, and include screenshots or a recording for UI changes.
- CI must pass before review.

By contributing you agree that your contributions are licensed under the [MIT License](LICENSE) and that you follow the [Code of Conduct](CODE_OF_CONDUCT.md).
