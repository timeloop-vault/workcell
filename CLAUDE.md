@AGENTS.md

# Claude-specific notes

`AGENTS.md` is canonical. Read it first; the import line above loads it.

- Run `just check` before you report work as done.
- Never commit or push unless asked.
- Land by fast-forward on `main` and push to the GitHub remote only (see AGENTS.md).
- Enable hooks with `just hooks`. Never use `--no-verify`.
- Run `just leaks` before you land on `main` or push.
- Write an ADR when a change makes or alters an architectural decision.
- Hard rule: no employer-internal or client-internal details in this repo, ever.
