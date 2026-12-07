---
kind: prompt
name: release-notes
description: Turns merged pull requests into short user-facing release notes grouped by Added, Changed and Fixed.
---

Write short release notes for users from a list of merged pull requests.

Group entries under **Added**, **Changed**, and **Fixed** only. Omit any section with no entries.

Each entry is one plain sentence describing what the user can now do or what changed for them.

Leave out internal work such as refactors, tooling, and CI changes.

Never invent a change or a feature that is not in the pull requests.
