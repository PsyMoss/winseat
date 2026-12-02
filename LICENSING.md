# Licensing

Winseat is free for developers and enthusiasts. Companies that ship the core inside a closed
product buy a commercial license instead.

| Part | Paths | License |
|---|---|---|
| Core | `crates/winseat-hook`, `crates/winseat-core`, `crates/winseat`, `crates/winseatd`, `packaging/macos` | [AGPL-3.0-only](LICENSE-AGPL) |
| Clients and everything else | `crates/winseat-proto`, `crates/winseat-probe`, `crates/winseat-panel`, `clients/`, `plugins/`, `tests/`, `docs/`, other files | [MIT](LICENSE-MIT) |

What this means in practice:

- **Using Winseat** (running `winseatd`, driving it over HTTP or MCP from your scripts, agents
  or tests) is free, and your own programs that talk to it stay under your own license: the MIT
  clients and the protocol do not pull them under the AGPL.
- **Companies** may use it internally for free, for evaluation and in production alike.
- **Changing the core and distributing it, or offering it to others over a network**, means
  publishing your changes under the AGPL-3.0.
- **Shipping the core inside a closed-source product** without the AGPL terms needs a commercial
  license: see [COMMERCIAL.md](COMMERCIAL.md).

Each Cargo crate and the Python package declare their license in their manifest.

The panel (`crates/winseat-panel`) is built with [Slint](https://slint.dev), used under the Slint
Royalty-free Desktop license; the attribution it asks for is in the panel's About view ("i" in
its title strip).
