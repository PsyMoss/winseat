# Winseat plugin for Claude Code

Lets Claude run UI tests and agents in several real windows at once, each with its own virtual
mouse, keyboard and focus, while you keep working (Windows, Linux, macOS).

## Install

```
/plugin marketplace add PsyMoss/winseat
/plugin install winseat@winseat
```

The plugin starts `winseatd mcp`, so `winseatd` must be on your PATH: build it from source
(`cargo build --release` in the Winseat repo) or take it from the Releases page. Run
`/winseat-setup` to check everything.

## Use

- `/winseat-test open example.com in Chrome and check the title; open Notepad and type hello`
- Or just ask: "test the login form of my app in two browsers at the same time".

The `parallel-ui-tests` skill tells Claude to give every test its own window and a throwaway
browser profile, to look at screenshots before clicking, and to clean up afterwards.
