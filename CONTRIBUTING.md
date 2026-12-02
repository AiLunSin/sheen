# Contributing

## Before you start

- Windows 10 or 11 with a Direct3D 12 GPU driver.
- Rust 1.85 or newer.

```console
cargo build --workspace
cargo test --workspace
```

## Checks

Run these before opening a pull request:

```console
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All three run in CI on `windows-latest`.

## What is useful

- **Effects you wanted and could not write.** A pack that the format cannot
  express is a concrete argument for a missing feature.
- **Bugs with a minimal reproduction**: the pack, the command, the output.
- **Small fixes** to the renderer, validator or platform layer.

Large architectural rewrites are unlikely to be merged without prior
discussion. Open an issue first.

## The format is a contract

Effect packs and the JSON interface are versioned together. Changing any of the
following is a breaking change and should be called out in the pull request:

- command names or flags
- exit codes
- error and warning `code` values
- manifest fields
- binding slots or the `Params`/`Input` layouts
- the `.sheen` archive layout

Adding a sample effect does not require a change to any of those.

## Style

- Keep the platform-independent crates free of Windows types. OS code belongs
  in `sheen-win`.
- Text and JSON output must be rendered from the same values.
- New behaviour needs a test that would fail without it.
- Comments should explain why, not restate the code.

## Conduct and security

Participation is covered by [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md). Report
vulnerabilities privately as described in [SECURITY.md](SECURITY.md), not in a
public issue.

## License

By submitting a pull request you agree that your contribution is licensed under
the MIT license. No CLA is required.
