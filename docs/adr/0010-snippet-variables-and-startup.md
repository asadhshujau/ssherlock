# 0010 — Snippet variables, runs on many hosts, and startup timing

**Status:** accepted · 2026-12-02

## Context
Phase 6 runs saved scripts in three places: typed into a terminal (SNIP-04), on many hosts at
once (SNIP-05, CONN-26), and when a shell starts (SNIP-06, CONN-16). Scripts ask for values
with `{{name}}`, `{{name:default}}` and `{{secret:name}}` (SNIP-03). Shell scripts already use
double braces for other things: Go templates in `docker -f` and `kubectl -o go-template` use
them, for example. And nothing tells us when a remote shell is ready for input.

## Decision
- **Syntax.** Only `{{` + optional `secret:` + a name (`[A-Za-z_][A-Za-z0-9_-]*`, at most 64
  characters) + an optional `:default` + `}}` on one line is a variable. Anything else in braces
  stays as text, so `{{.State.Running}}` passes through untouched. `\{{` writes literal braces
  where they would otherwise read as a variable (`\{{end}}`), as Handlebars does. Parsing never
  fails. A filled-in script is a `SecretString`, because a secret value may be in it.
- **Many hosts.** Each host gets a fresh connection that runs the script over an exec channel
  with no pty (`spawn_command`), so stdout and stderr stay apart and stdin is closed. It's what
  `ssh host 'script'` does. A command that insists on a terminal fails, as it does there.
- **Startup.** The script is typed into each new shell once its output has paused for 400 ms,
  taken as the prompt waiting, or after 3 s at most. Variables are asked for before the tab
  connects. Reconnects type it again with the same values.

## Consequences
- Existing scripts with braces mostly keep working. `{{end}}`-style words need `\`.
- Exec runs can't answer interactive prompts. Those belong in a terminal tab.
- The quiet-period heuristic can type early into a shell that pauses mid-login, or late after
  a chatty one. Shell integration (OSC 133, Phase 9) can replace it with a real prompt signal.
