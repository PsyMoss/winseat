# Winseat for OpenCode

The same skill and commands as the Claude Code plugin, for [OpenCode](https://opencode.ai):
OpenCode runs UI tests and agents in several real windows at once, each with its own virtual
mouse, keyboard and focus, while you keep working.

## Install

Copy the two folders into your OpenCode config, for every project:

```
~/.config/opencode/commands/   ← commands/winseat-test.md, commands/winseat-setup.md
~/.config/opencode/skills/     ← skills/winseat/
```

or into `.opencode/commands/` and `.opencode/skills/` of one project. Then run `/winseat-setup`
in OpenCode: it finds `winseatd` (from the [Releases](https://github.com/PsyMoss/winseat/releases)
page or your own `cargo build --release`), connects it as the `winseat` MCP server and checks the
OS prerequisites. Restart OpenCode and run it once more to confirm.

To connect the server by hand instead:

```
opencode mcp add winseat --global -- "C:\path\to\winseatd.exe" mcp
```

## Use

- `/winseat-test open example.com in Chrome and check the title; open example.org in Firefox and read the heading`
- Or just ask: "test the login form of my app in two browsers at the same time".
