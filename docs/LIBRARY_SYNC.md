# Synchronizing your snippet library with Git

WayExpand has no account or cloud service. To use the same snippets on several
machines, keep the library in a Git repository and use any remote you like
(GitHub, GitLab, Gitea, a private server) or none at all for local history.
Syncthing or similar tools work too, by syncing the repository directory.

## Set up

```sh
wayexpand sync init --remote git@example.com:you/wayexpand-snippets.git
```

This makes the configuration directory (`~/.config/wayexpand`) a Git
repository that tracks only the library: `expansions.toml` and any
`snippets.d/*.toml` files. Portal tokens, usage statistics, GUI preferences,
and Action Broker configuration are excluded by the generated `.gitignore` and
never leave the machine. Git uses your normal credentials and SSH keys.

Sync always acts on that directory's repository. It removes the variables
that would point git elsewhere (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`
and the rest of `git rev-parse --local-env-vars`), which git sets while it
runs hooks. Your Git configuration still applies, including credential
helpers, `core.sshCommand`, and hooks.

When `wayexpand sync` is given a custom configuration path, that file's
filename is tracked as the library's primary configuration instead of
`expansions.toml`. Other machines must use the same filename and point WayExpand
at that file; layered snippets remain in the sibling `snippets.d/` directory.

On another machine, clone the repository into the configuration directory (or
run `sync init` there with the same remote once its own library is empty or
merged).

## Sync

```sh
wayexpand sync          # or Library → Sync library in the GUI
wayexpand sync status
```

Each sync:

1. refuses to commit a library that does not validate;
2. commits local changes;
3. rebases onto the remote;
4. validates the merged library, rolling back to your local version if the
   merge would make it invalid (for example a duplicate trigger);
5. pushes exactly the commit it checked, without force, and asks a running
   daemon to reload. Commits made meanwhile wait for the next sync.

A synced library is static text by default: sync refuses a library that
contains command snippets or hotkeys, so write access to the repository cannot
become the power to run programs on your machine. If you keep commands in a
repository you control, review the fetched commit and approve it explicitly:

```sh
wayexpand sync --allow-executable --approved-revision <full-commit-id>
```

The revision must be the exact commit fetched from `origin`. See
[ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) for managed deployments.

A genuine conflict (both machines changed the same snippet) stops before
anything changes and asks you to resolve it with Git in the configuration
directory. Snippets carry stable IDs, so most edits on different machines merge
cleanly. Nothing syncs automatically.
