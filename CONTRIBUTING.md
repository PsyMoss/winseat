# Contributing

Thanks for helping. Bug reports, tests on new apps and pull requests are all welcome.

## Before you start

- Read [LICENSING.md](LICENSING.md). Contributions need the one-time [CLA](CLA.md).
- For larger changes, open an issue first so we can agree on the approach.
- Everything in the repo is English: code, comments, docs and commit messages.

## Making a change

1. Fork, then create a branch from `main`.
2. Build and test (details in [BUILDING.md](BUILDING.md)):
   ```
   cargo build --release
   cargo test --release
   ```
   On Windows also run the end-to-end input test for both bitnesses:
   `python tests/e2e/run_e2e.py --bits 64` and `--bits 32`.
   Python client: `cd clients/python && python -m unittest discover -s tests`.
3. Keep it simple: small functions, short comments that say why, no new dependency without a
   reason in the PR.
4. Commit messages: short, imperative, under about 50 characters (`hook: block focus stealing`).
5. Open a pull request. CI builds and tests Windows x64, Linux and the Python client with
   warnings as errors; it must be green. Windows 32-bit and macOS run before each release, or on
   a PR with the `full-ci` label.

## Safety rules for changes

- Never move the user's real cursor, take their focus or send input outside the target app.
- Never log typed text.
- Keep the deny list (anti-cheat, credential and UAC prompts) impossible to turn off.
