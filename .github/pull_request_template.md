## What and why

<!-- One or two sentences: the problem and the change. Link the issue. One topic per pull request. -->

## How it was tested

<!-- System (Linux/Windows), distribution, GPU and driver, the scene, settings. For a performance claim,
     before/after numbers from runs of the same scene, back to back. -->

## Checklist

- [ ] It builds (`tools/linux/dcargo build --profile fast -p sunset` on Linux) and `sunset-shader`'s tests pass.
- [ ] A change to a file Sunset shares with its upstream is a one-line hook in `tools/sunset/hooks.py`
      (see CONTRIBUTING.md); new code lives in files of Sunset's own.
- [ ] No game files, assets, dumps or keys, and no game title, publisher, character or place anywhere
      (code, comments, commit messages, this description).
- [ ] New `SUNSET_*` switches are listed in `docs/environment-variables.md`.
