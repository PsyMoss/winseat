# Security policy

Winseat sends input to other programs and takes screenshots, so security problems matter a lot.

## Reporting a vulnerability

Please do **not** open a public issue. Use GitHub's private reporting instead:
**Security → Report a vulnerability** on the repository page. Include the OS, the Winseat
version or commit, what an attacker can do, and the steps to reproduce.

We aim to reply within a week and to fix serious issues before they are disclosed.

## What counts

For example: a way to drive an app without the token, to inject into a process that should be
refused (anti-cheat, password or UAC prompts, elevated apps, the deny list), to make a launched
app take the user's foreground or input, to read typed text from logs, or to run code with the
macOS permissions granted to Winseat.app.

## Supported versions

Until 1.0, only the latest release and `main` get security fixes.
