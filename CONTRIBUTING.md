# Contributing to Sunset

Thank you for helping. A few rules keep the project legal, mergeable with its upstream, and stable.

## Legal

- **No game files, code, assets, keys or firmware**, not even in an issue or a screenshot's
  attachment, and no links to them. Do not name games in code, commits or issues beyond the
  project name the code already uses.
- Contributions are under GPL-3.0-or-later. By opening a pull request you state that you wrote the
  change or have the right to give it under that license. Code taken from another project keeps its
  author's credit (in `CREDITS.md` and the commit message) and must have a compatible license.
- No private SDK or documentation under NDA, paraphrased or not.

## Branches

- `main`: what is released and known stable. Only merges from `dev`, after a test run.
- `dev`: integration. Pull requests go here.
- `feature/<topic>`: one branch per change, from `dev`. Upstream alignments get `feature/larp-<commit>`.

## Changes and upstream

Sunset follows its upstream engine. To keep every alignment a plain merge:

- Put Sunset's code in **files upstream does not have** (named `sunset_*.rs`, or under
  `crates/sunset_linux-*`, `launcher/`, `tools/sunset/`).
- When an upstream file must change, make it a **one-line hook** in `tools/sunset/hooks.py`
  (upstream text, Sunset text), not a hand edit. The script reports a hook whose upstream text has
  gone, and a menu option nobody has classified.
- Upstream versions are merged by the maintainers (the same rename as our tree)
  on top of branch `amont/larp-sunset`, then `hooks.py` is run.

## Pull requests

- One change per pull request, small enough to review. Say what it fixes or adds, how you tested it
  (Linux, Windows, which GPU), and what you did not test.
- Commit messages: `type(scope): what changed` (`fix`, `feat`, `perf`, `docs`, `test`, `chore`), in
  English, in the present tense.
- It must build (`tools/linux/dcargo check -p sunset` on Linux) and keep the tests passing
  (`tools/linux/dcargo test -p sunset-shader`, with `LD_LIBRARY_PATH` naming the folder that
  holds DXC's `libdxcompiler.so`).
- A performance claim needs measurements next to the code before the change, in the same scene and
  state of the machine.
- Say so when a change was written with an AI assistant, and check it as your own.

## Issues

Attach the logs of the run (F1, Tools, the logs zip; or `sunset zip-logs`), your GPU, driver and
system, and the build line of the F3 panel. Look through the files before you post them.
