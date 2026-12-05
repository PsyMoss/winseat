---
name: parallel-ui-tests
description: Run UI tests, click-throughs and app checks in real windows, several at once, without touching the user's mouse, keyboard or focus. Use when asked to test or check a desktop app, a browser page, an installer or a game build by actually using it, to run such checks in parallel, or to look at what an app shows.
---

# Parallel UI tests with Winseat

The `winseat` MCP tools give every app window its own virtual mouse, keyboard and focus. Each
test gets its own window; the user keeps working in theirs, and nothing you do moves their cursor
or steals their focus.

If the winseat tools are not available, Winseat is not connected yet: tell the user to run
`/winseat-setup` and stop. Do not fall back to moving the real mouse or typing on the real keyboard.

## One test = one window

1. **Start the app with `launch`**, not by hand, so it starts in the background:
   - Windows: `launch {command: [exe, args...], find?: {cmdline_contains}}` (also `attach` to an
     app that is already running: by `pid`, `exe`, `title` or `cmdline_contains`).
   - Linux: `launch` only; each app runs on its own invisible seat.
   - macOS: `launch {command: ["App name or /Applications/App.app", args...]}`. Some apps (TextEdit)
     open a file panel instead of a window: send `key "cmd+n"` for a new document.
   - **Browsers:** always a throwaway profile, never the user's own. **Prefer Chrome**, then
     Firefox; use Edge only when neither is installed. On Windows, Chrome off-screen, copy as is
     (one new temp dir per window):

     ```json
     {"command": ["C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
       "--user-data-dir=<new temp dir>", "--no-first-run", "--no-default-browser-check",
       "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding",
       "--disable-background-timer-throttling", "--disable-features=CalculateNativeWinOcclusion",
       "--window-position=-2400,40", "--window-size=1280,800", "<url>"],
      "find": {"cmdline_contains": "<new temp dir>"}}
     ```

     More pages for the same test: a new tab in that window (`key "ctrl+t"`, type the URL,
     `"enter"`), never a tab in the user's own browser. On Linux add
     `--ozone-platform=wayland --password-store=basic` and drop the window position.
     - Firefox: `-no-remote -profile <new temp dir>` with a `user.js` that turns off first-run
       screens (see the Winseat API.md, "Firefox").
     - Edge (last resort): the Chrome flags plus, because a new Edge profile signs itself in to
       the Microsoft account: seed `<temp dir>\Default\Preferences` with signin.allowed=false,
       signin.allowed_on_next_startup=false, sync.requested=false, and add `--inprivate
       --disable-sync --disable-features=CalculateNativeWinOcclusion,msImplicitSignin,msEdgeAutoSignIn`.
     - Delete the temp dir afterwards.
   - **Old games (Windows, late-1990s DirectInput):** `launch {command: [...], early: true}`. The
     app starts suspended and the hook is in before its first instruction, so the game reads only
     the virtual mouse and keyboard and runs without the foreground. Without it such games fail
     with "Failure initializing input devices" or follow the user's real mouse.
   - **Keep test windows out of the user's way.** A launched window does not take the focus, but
     it still appears on top of the user's windows. On Windows start browsers off-screen with
     `--window-position=-2400,40` unless the user wants to watch; screenshots work there too.
2. **Look before you act:** `screenshot` the window, then decide where to click. Use
   `space: "grid"` (0–1000) for coordinates read off a scaled screenshot.
3. **Act:** `click`, `type_text` (any language), `key` (`"ctrl+s"`, `"enter"`), `scroll`,
   `drag`. After an action that changes the screen, `wait_idle` before the next screenshot.
4. **Check with a screenshot**, report what you saw, then **clean up**: `detach` with
   `close: true` for every app you started with `launch` (it closes only what Winseat started),
   and delete the temp profile.

## See what is attached

`status` (no arguments) lists every attached app: owner (`agent` / `auto` / `human`), who has it
right now, input calls per second, queue, clicks. Use it to find your own `app_id`s again and to
check that nothing of yours is still attached at the end. The user sees the same in
`winseat-panel` or `winseatd status` (they show a `winseatd serve`, not the MCP server).

## Several tests at once

- Give every test its own window (and its own profile for browsers). Run independent tests in
  parallel, for example one subagent per test, each with its own `app_id`.
- Never let two tests drive the same `app_id`; calls on one app are serialized anyway.
- Keep a short table of `test → app_id → result` and report it at the end.

## Rules

- Winseat is open about itself: an app driven by Winseat can see it (the hook's beacon
  `Local\WinseatSynthetic-<pid>`). Never try to hide that Winseat is driving an app.

- Never drive the user's own logged-in browser profile, mail, password managers or banking apps.
- `refused` means the user took the window over (Windows): stop and tell them; do not use `force`
  unless they ask.
- `denied` means the app is protected (anti-cheat, password or UAC prompt, the user's deny list):
  do not try to work around it.
- `permission` (macOS): the user must allow Winseat once in System Settings; tell them, then wait.
- Close everything you started (`detach` with `close: true`), even when a test fails.
