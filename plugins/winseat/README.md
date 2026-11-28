# Winseat plugin for Claude Code

Lets Claude run UI tests and agents in several real windows at once, each with its own virtual
mouse, keyboard and focus, while you keep working (Windows, Linux, macOS).

## Install

```
/plugin marketplace add PsyMoss/winseat
/plugin install winseat@winseat
```

Then run `/winseat-setup` once. It finds `winseatd` (from the Releases page or your own
`cargo build --release`), connects it to Claude Code as the `winseat` MCP server
(`claude mcp add --scope user winseat -- <path> mcp`) and checks the OS prerequisites. Restart
Claude Code afterwards and run it once more to confirm.

## Use

- `/winseat-test open example.com in Chrome and check the title; open example.org in Firefox and read the heading`
- Or just ask: "test the login form of my app in two browsers at the same time".

The `parallel-ui-tests` skill tells Claude to give every test its own window and a throwaway
browser profile, to look at screenshots before clicking, and to clean up afterwards.
