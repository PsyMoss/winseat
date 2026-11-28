---
description: Run one or more UI checks in their own windows with Winseat, in parallel
argument-hint: <what to test, e.g. "open example.com in Chrome and check the title; open example.org in Firefox and read the heading">
---

Use the parallel-ui-tests skill to run these checks, one window per check, in parallel where they
are independent: $ARGUMENTS

Before starting, call the winseat `list_windows` tool once. If the winseat tools are missing or
fail to start, tell the user to run /winseat-setup.

At the end give a short table: check, window (app_id), result, and one screenshot per failing
check. Close every window you launched (`detach` with `close: true`) and delete every temporary profile you created.
