# The library Keleustes ships

Same layout as a person's own library (docs/library.md). Everything here is
compiled into the app by `crates/kls-builtin`, and a test runs every file
through the checks its kind has.

| Folder | What a file here does |
|---|---|
| `recommendations/` | Default recommendation rules (docs/recommendations.md) |
| `git-hooks/` | Checks that recommended git hooks run (docs/recommendations.md) |
| `model-advice/` | Default advice for finding a local model (docs/local-llm.md) |
| `launch-profiles/` | Built-in ways to start a local model server, also used by `kls-broker` (docs/local-llm.md) |
| `readiness/` | Default changes to readiness rules (docs/readiness.md) |
| Any other kind | A read-only copy under `builtin/` that people can make their own |

Files of one kind apply in name order, then the person's own files.

To offer a file from your own library, use **Propose to Keleustes** in Library,
Files (docs/library.md, Proposing a file to Keleustes).
