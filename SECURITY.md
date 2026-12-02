# Security policy

## Supported versions

Security fixes are applied to the latest release on `main`. Older pre-release
snapshots are not maintained.

## Reporting a vulnerability

Report vulnerabilities through GitHub's private vulnerability reporting:

1. Open the repository's **Security** tab.
2. Choose **Report a vulnerability**.
3. Include the affected version, a reproduction, and the impact you expect.

Do not open a public issue for an unfixed vulnerability.

You can expect an initial response within a few days. Please allow time for a fix
and a release before publishing details.

## Scope

Sheen runs locally and opens no listening socket by default. Areas worth
reviewing:

- The overlay window and its DirectComposition surface
- Screen capture and pointer input
- `sheen-service`: it binds `127.0.0.1`, requires an access token for `/api/*`,
  and spawns the `sheen` binary
- `sheen-mcp`: it spawns the `sheen` binary and returns its output
- Handling of `LLM_API_KEY` and generated pack files

The web UI is intended for the local machine. Binding it to a non-loopback
address is not supported.

## Dependencies

Dependency updates are proposed by Dependabot and reviewed like any other change.
Vulnerabilities in `wgpu`, `naga`, the `windows` crate, `tiny_http` or `ureq`
should be reported the same way.
