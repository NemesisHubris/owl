# Running Owl in CI

`owl -p "<prompt>"` runs one prompt without the screen and prints the reply, so it can run in a
pipeline. In CI nobody can answer a question, so choose the permission mode on purpose and give it
a key from the CI system's secrets, never from the repository.

## Read-only pull request review on GitHub

This workflow asks Owl to review a pull request and comments the result. `--mode plan` makes the
run read-only: it can read files and search, and it cannot edit or run commands. The comment is
posted by the workflow, not by Owl.

```yaml
name: owl-review
on: pull_request

permissions:
  contents: read
  pull-requests: write

jobs:
  review:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - name: Install Owl
        run: curl -fsSL https://raw.githubusercontent.com/NemesisHubris/owl/main/install.sh | OWL_VERSION=0.6.2-beta.1 OWL_INSTALL_DIR="$HOME/.local/bin" sh
      - name: Review
        env:
          # Use the key of the provider you set up; see `owl --help`, section Environment.
          LUMO_API_KEY: ${{ secrets.LUMO_API_KEY }}
        run: |
          "$HOME/.local/bin/owl" --mode plan --max-turns 30 \
            -p "Review the changes in this pull request (git diff origin/${{ github.base_ref }}...HEAD) for bugs and security problems. Report each as file:line, how bad it is and a fix. Change nothing." \
            > review.md
      - name: Comment
        env:
          GH_TOKEN: ${{ github.token }}
        run: gh pr comment ${{ github.event.pull_request.number }} --body-file review.md
```

Notes:

- The pull request's files and comments are text written by someone else. Keep the run read-only
  (`--mode plan`), as above, so nothing in them can make Owl change or run anything.
- Pin the Owl version (`OWL_VERSION`), and set `permissions` to the least the job needs.
- A pull request from a fork gets no secrets by default, so this job does not run for forks.
- Never use `--yolo` in CI on code you did not write.
