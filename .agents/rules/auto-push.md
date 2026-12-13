# Auto-Push Significant Changes (Feature Branch Only)

- When a significant change is completed and verified (`cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass):
  1. Scan modified/staged files to confirm zero API keys, credentials, tokens, emails, or personal paths.
  2. Commit with repository-local privacy-safe author (`rogstrix-sys <rogstrix-sys@users.noreply.github.com>`) using Conventional Commits.
  3. Push automatically to the active working/feature branch (`feat/window-notch` on `origin` `https://github.com/rogstrix-sys/window-notch-.git` with `http.sslBackend = openssl`).
- NEVER push directly to `main` without explicit user permission.
